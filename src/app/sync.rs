//! Cross-device sync integration.
//!
//! Bridges the app's data model onto `nova-sync`'s generic record store:
//!
//! * **Decompose** — each persisted collection is split into per-record keys
//!   (`library/{[type,id]}`, `progress/{key}`, `addons/{url}`, `settings/{field}`,
//!   `category/{name}`) and pushed with [`notify_*`] whenever the app
//!   persists. Removed keys become tombstones (detected by diffing against
//!   the store).
//! * **Materialize** — remote changes announced by the engine are rebuilt
//!   into the app's own types here and re-rendered through the existing
//!   apply/refresh paths.
//!
//! Applying remote records sets [`APPLYING`] so the notify hooks stay quiet
//! (a remote change must not echo back as a local one).

use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const DOMAIN_LIBRARY: &str = "library";
pub(crate) const DOMAIN_PROGRESS: &str = "progress";
pub(crate) const DOMAIN_LAST_STREAM: &str = last_stream::DOMAIN;
pub(crate) const DOMAIN_PLAYBACK_PREFERENCES: &str = "playback_preferences";
use super::playback_preferences::PREFERENCES_KEY;
use nova_config::playback_preferences::PreferenceValue;
pub(crate) const DOMAIN_VIEWING_ACTIVITY: &str = "viewing_activity";
pub(crate) const DOMAIN_HISTORY_HIDDEN: &str = "watch_history_hidden";
pub(crate) const DOMAIN_NEW_EPISODES_HIDDEN: &str = "new_episodes_hidden";
pub(crate) const DOMAIN_PACKAGES: &str = addon_packages::DOMAIN;
pub(crate) const DOMAIN_PLUGIN_SETTINGS: &str = "plugin_settings";
pub(crate) const DOMAIN_ADDONS: &str = "addons";
pub(crate) const DOMAIN_SETTINGS: &str = "settings";
pub(crate) const DOMAIN_CATEGORY: &str = "category";
/// Continue Watching removals, one record per item id (`hidden_at` unix secs).
/// App-side only: a new domain name travels as a string, so peers that predate
/// it simply ignore it.
pub(crate) const DOMAIN_CONTINUE_HIDDEN: &str = "continue_hidden";

/// Account membership is shared; every user-data domain is qualified even for
/// the migrated default profile. Switching locally never changes this directory.
pub(super) const SCOPED_DOMAINS: &[&str] = &[
    last_stream::FAMILY_DOMAIN,
    release_reminders::DOMAIN,
    smart_offline::DOMAIN,
    watch_queue::ITEMS,
    watch_queue::ORDER,
    watch_queue::CURSOR,
    super::profile_policy::DOMAIN,
    DOMAIN_LIBRARY,
    DOMAIN_PROGRESS,
    DOMAIN_LAST_STREAM,
    DOMAIN_PLAYBACK_PREFERENCES,
    activity_sync::BOOKMARKS,
    activity_sync::STATS,
    DOMAIN_VIEWING_ACTIVITY,
    DOMAIN_HISTORY_HIDDEN,
    DOMAIN_NEW_EPISODES_HIDDEN,
    DOMAIN_PACKAGES,
    DOMAIN_PLUGIN_SETTINGS,
    DOMAIN_ADDONS,
    DOMAIN_SETTINGS,
    DOMAIN_CATEGORY,
    DOMAIN_CONTINUE_HIDDEN,
    nova_tracking::peer::TRACKING_DOMAIN,
    nova_tracking::TRACKING_COMPLETION_DOMAIN,
    stremio::DOMAIN,
    list_services::DOMAIN,
];

pub(super) fn profile_domain(domain: &str) -> String {
    if SCOPED_DOMAINS.contains(&domain) {
        profiles::ProfileStore::capture().domain(domain)
    } else {
        domain.to_owned()
    }
}

/// Preserve legacy record clocks and snapshots in one transaction. In particular
/// progress action registers must not be restamped as a fresh watch action.
pub(super) fn migrate_legacy_profiles() -> nova_sync::Result<()> {
    let snapshots = profiles::legacy_snapshot_migration_entries()?;
    let owner = nova_sync::local_store()?;
    let mut store = owner.lock().unwrap();
    for (key, value) in snapshots {
        store.queue_extra(&key, value);
    }
    for domain in SCOPED_DOMAINS {
        store.migrate_domain(domain, &nova_sync::profile_domain("default", domain))?;
    }
    let legacy_keys = store.extra_value("sync:library_keys_v2")?.is_none();
    for domain in store.domains() {
        if nova_sync::parse_profile_domain(&domain).is_some_and(|(_, base)| base == DOMAIN_LIBRARY)
        {
            if legacy_keys {
                migrate_library_removals(&mut store, &domain)?;
            }
            migrate_library_keys(&mut store, &domain)?;
        }
    }
    store.queue_extra("sync:library_keys_v2", Some("true".into()));
    store.save()
}

/// Run once before networking can introduce canonical typed keys. Bare
/// tombstone keys cannot be distinguished from opaque native IDs that happen
/// to look like JSON tuples, so preserve their authority outside that namespace.
fn migrate_library_removals(store: &mut nova_sync::Store, domain: &str) -> nova_sync::Result<()> {
    let key = format!("sync:library_legacy_removals:{domain}");
    let mut barriers: std::collections::BTreeMap<String, nova_sync::Version> = store
        .extra_value(&key)?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()?
        .unwrap_or_default();
    let versions = store.domain_digest(domain).unwrap_or_default();
    for (id, version) in versions {
        if store
            .record(domain, &id)
            .is_some_and(|row| row.is_deleted())
        {
            if barriers.get(&id).is_none_or(|old| version.newer_than(old)) {
                barriers.insert(id.clone(), version);
            }
            store.remove_migrated_record(domain, &id);
        }
    }
    store.queue_extra(&key, Some(serde_json::to_string(&barriers)?));
    Ok(())
}

/// Upgrade legacy bare IDs and their materialized baseline without restamping
/// user actions. Untyped legacy tombstones remain deletion barriers: historical
/// removal addressed every type sharing that ID, including offline peers.
fn migrate_library_keys(store: &mut nova_sync::Store, domain: &str) -> nova_sync::Result<()> {
    let baseline_key = format!("sync:baseline:{domain}");
    if let Some(raw) = store.extra_value(&baseline_key)? {
        let baseline: std::collections::BTreeMap<String, String> =
            decode_projection_record(DOMAIN_LIBRARY, "baseline", &raw)?;
        let mut typed = std::collections::BTreeMap::new();
        for (key, value) in baseline {
            let entry: LibraryEntry = decode_projection_record(DOMAIN_LIBRARY, &key, &value)?;
            let canonical = library::library_key(&entry.type_, &entry.id);
            if key == canonical || !typed.contains_key(&canonical) {
                typed.insert(canonical, value);
            }
        }
        store.queue_extra(&baseline_key, Some(serde_json::to_string(&typed)?));
    }
    let barriers: std::collections::BTreeMap<String, nova_sync::Version> = store
        .extra_value(&format!("sync:library_legacy_removals:{domain}"))?
        .map(|raw| decode_projection_record(DOMAIN_LIBRARY, "removal barriers", &raw))
        .transpose()?
        .unwrap_or_default();
    let entries = store
        .records(domain)
        .into_iter()
        .map(|(key, raw)| {
            decode_projection_record::<LibraryEntry>(DOMAIN_LIBRARY, &key, &raw)
                .map(|entry| (key, entry))
        })
        .collect::<nova_sync::Result<Vec<_>>>()?;
    let rekeys = entries
        .iter()
        .filter_map(|(key, entry)| {
            let canonical = library::library_key(&entry.type_, &entry.id);
            (key == &entry.id && key != &canonical).then(|| (key.clone(), canonical))
        })
        .collect::<Vec<_>>();
    store.migrate_record_keys(domain, &rekeys);
    for (_, entry) in entries {
        let canonical = library::library_key(&entry.type_, &entry.id);
        // A startup-captured legacy removal carries its original clock. Never
        // infer legacy authority from a current typed key that resembles an ID.
        if let Some(version) = barriers.get(&entry.id) {
            store.apply(
                domain,
                &canonical,
                nova_sync::Record {
                    value: None,
                    version: *version,
                },
            );
        }
    }
    Ok(())
}

// Origin is scoped to synchronous work on this thread, not a global flag that
// could suppress an unrelated mutation on another worker. Nesting is safe.
thread_local! { static APPLYING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

/// Whether the current write is an apply of remote data (suppresses echo).
pub(crate) fn applying() -> bool {
    APPLYING.with(|depth| depth.get() != 0)
}

pub(super) struct ApplyingGuard(std::marker::PhantomData<Rc<()>>);

impl ApplyingGuard {
    pub(super) fn new() -> Self {
        APPLYING.with(|depth| depth.set(depth.get() + 1));
        Self(std::marker::PhantomData)
    }
}

impl Drop for ApplyingGuard {
    fn drop(&mut self) {
        APPLYING.with(|depth| depth.set(depth.get() - 1));
    }
}

struct ProjectionStore(std::sync::Arc<Mutex<nova_sync::Store>>);
impl ProjectionStore {
    fn records(&self, domain: &str) -> Vec<(String, String)> {
        self.0.lock().unwrap().records(&profile_domain(domain))
    }
}
fn projection_store() -> Option<ProjectionStore> {
    nova_sync::local_store().ok().map(ProjectionStore)
}

/// Wire format for one synced addon entry. `label` travels so every device
/// shows the same name (empty from older peers, then derived locally).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SyncedAddon {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capabilities: Option<nova_providers::ProviderCapabilities>,
    #[serde(default)]
    label: String,
    enabled: bool,
    #[serde(default)]
    configure_ok: Option<bool>,
}

#[cfg(test)]
fn merged_addon_capabilities(
    incoming: Option<nova_providers::ProviderCapabilities>,
    local: Option<nova_providers::ProviderCapabilities>,
) -> nova_providers::ProviderCapabilities {
    incoming.or(local).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Decompose: push local writes into the sync store
// ---------------------------------------------------------------------------

/// Insert/update `records` and tombstone any live key of `domain` not
/// present in the list, as one batched store write (a seed of a large library
/// would otherwise save once per record).
fn sync_records(domain: &str, records: Vec<(String, String, u64)>) {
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

fn prepare_snapshot_semantics(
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
fn snapshot_metadata_committed(owner: &profiles::ProfileStore, key: &str) {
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
    static BEFORE_SNAPSHOT_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn before_snapshot_commit() {
    if let Some(hook) = BEFORE_SNAPSHOT_COMMIT.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_SNAPSHOT_BARRIER: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> = const { std::cell::RefCell::new(None) };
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

/// Rebase actual local field edits while the owner and serialized writer are
/// held. Reading before this boundary would allow another committed projection
/// to be overwritten between the read and the snapshot commit.
pub(super) fn persist_settings_patch<T: Serialize + serde::de::DeserializeOwned + Default>(
    owner: &profiles::ProfileStore,
    key: &str,
    patch: &settings::field_edits::SettingsPatch,
    admitted: bool,
) -> Result<(), String> {
    let source = (!admitted).then(profiles::capture);
    if source
        .as_ref()
        .and_then(|source| source.session.as_ref())
        .is_some_and(|session| !session.authoritative_edits_allowed())
    {
        return Err("Profile reload in progress; edit not accepted".into());
    }
    persistence::flush()?;
    owner
        .run(|| -> nova_sync::Result<()> {
            if !writable_key(key) {
                return Err(invalid_projection_record(DOMAIN_SETTINGS, key).into());
            }
            let handle = nova_sync::local_store()?;
            let device = nova_sync::local_device()?;
            let mut live = handle.lock().unwrap();
            let _serial = profiles::WRITE_SERIAL.lock().unwrap();
            let _revision = owner.writing();
            // Close and raw writes use the same serialized boundary. A delayed
            // initial gate check must not write after an import closes it.
            if source
                .as_ref()
                .and_then(|source| source.session.as_ref())
                .is_some_and(|session| !session.authoritative_edits_allowed())
            {
                return Err(storage::Error::new(
                    storage::ErrorKind::Transaction,
                    "Profile reload in progress; edit not accepted",
                )
                .into());
            }
            if live
                .record("profile_deletions", owner.id())
                .is_some_and(|record| !record.is_deleted())
            {
                return Err(storage::Error::new(
                    storage::ErrorKind::Transaction,
                    "profile has been deleted",
                )
                .into());
            }
            let mut staged = live.clone();
            let old = staged.extra_value(&owner.key(key))?;
            let mut value: serde_json::Value = match old.as_deref() {
                Some(raw) => serde_json::from_str(raw)?,
                None => serde_json::to_value(T::default())?,
            };
            // Incoming records can precede their raw/UI receipt. Preserve those
            // choices too, including coupled settings groups, before local edits.
            if key == "settings" {
                let (local, explicitly_allowed) =
                    settings::recover_settings_for_patch(value.clone(), patch)
                        .ok_or_else(|| invalid_projection_record(DOMAIN_SETTINGS, "settings"))?;
                let mut merged =
                    merge_settings_fields(&local, &staged.records(&owner.domain(DOMAIN_SETTINGS)));
                // Record merge may rediscover the retained future value. Only
                // fields explicitly allowed before this edit may clear that
                // newly discovered protection after the merge.
                for field in explicitly_allowed {
                    allow_setting_field(&field);
                }
                if staged
                    .domain_digest(&owner.domain(DOMAIN_CATEGORY))
                    .is_some()
                {
                    let remote: BTreeSet<_> = staged
                        .records(&owner.domain(DOMAIN_CATEGORY))
                        .into_iter()
                        .map(|(name, _)| name)
                        .collect();
                    // Membership is synced; the existing raw order remains
                    // local authority until an actual local reorder is captured.
                    merged.categories.retain(|name| remote.contains(name));
                    let retained: BTreeSet<_> = merged.categories.iter().cloned().collect();
                    merged
                        .categories
                        .extend(remote.into_iter().filter(|name| !retained.contains(name)));
                }
                value = serde_json::to_value(&merged)?;
            }
            patch.apply(&mut value);
            serde_json::from_value::<T>(value.clone())?;
            let semantic =
                unified_search::prepare_snapshot_change(key, &serde_json::to_string(&value)?);
            let raw = serde_json::to_string(&value)?;
            let raw = if key == "settings" {
                preserve_settings_snapshot(
                    old.as_deref(),
                    &preserve_unsupported_settings(old.as_deref(), &raw),
                )
            } else {
                raw
            };
            let domains = if key == "settings" {
                let typed: CacheSettings = serde_json::from_value(value)?;
                vec![
                    (
                        DOMAIN_SETTINGS,
                        settings_fields_for_records(
                            &typed,
                            &staged.records(&owner.domain(DOMAIN_SETTINGS)),
                        ),
                    ),
                    (
                        DOMAIN_CATEGORY,
                        typed
                            .categories
                            .into_iter()
                            .map(|name| (name, "1".into(), 0))
                            .collect(),
                    ),
                ]
            } else {
                // Torrent preferences have no synced profile domains.
                Vec::new()
            };
            let mut changed = false;
            for (domain, records) in domains {
                changed |= nova_sync::prepare_snapshot(
                    &mut staged,
                    device,
                    &owner.domain(domain),
                    &records,
                    None,
                    false,
                    false,
                )?;
            }
            staged.queue_extra(&owner.key(key), Some(raw));
            nova_sync::publish(&mut live, staged, |staged| staged.save())?;
            let refresh = semantic
                .as_ref()
                .and_then(|semantic| unified_search::commit_snapshot_change(owner, semantic));
            snapshot_metadata_committed(owner, key);
            drop(live);
            drop(_revision);
            drop(_serial);
            if let Some(refresh) = refresh {
                unified_search::post_snapshot_change(refresh);
            }
            if changed {
                nova_sync::request_local_sync();
            }
            Ok(())
        })
        .map_err(|error| error.to_string())
}

fn addon_records(addons: &[AddonStore]) -> Result<Vec<(String, String, u64)>, serde_json::Error> {
    let mut records = addons
        .iter()
        .map(|addon| {
            Ok((
                addon.url.clone(),
                serde_json::to_string(&SyncedAddon {
                    capabilities: addon.capabilities,
                    label: addon.label.clone(),
                    enabled: addon.enabled,
                    configure_ok: None,
                })?,
                0,
            ))
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()?;
    records.push(addon_order_record(addons));
    Ok(records)
}

/// Package selection and addon membership are one durable user action. Archive
/// bytes are staged first; a failed metadata commit leaves the active addon intact.
pub(super) fn persist_package_state(
    addons: &[AddonStore],
    packages: &std::collections::BTreeMap<String, addon_packages::PackageDescriptor>,
) -> Result<(), String> {
    if !profiles::authoritative_edits_allowed() {
        return Err("Profile reload in progress; edit not accepted".into());
    }
    let commit = || -> nova_sync::Result<()> {
        if !profiles::writable(&profiles::current_id()) {
            return Err(storage::Error::new(
                storage::ErrorKind::Schema,
                "profile has been deleted",
            )
            .into());
        }
        if !writable_key("addons") || !writable_key(addon_packages::KEY) {
            return Err(storage::Error::new(
                storage::ErrorKind::Schema,
                "unreadable addon state retained",
            )
            .into());
        }
        let addon_raw = serde_json::to_string(addons)?;
        let package_raw = serde_json::to_string(packages)?;
        let domains = [
            (DOMAIN_ADDONS, addon_records(addons)?),
            (
                DOMAIN_PACKAGES,
                addon_packages::records(&package_raw)
                    .map_err(|e| storage::Error::new(storage::ErrorKind::Schema, e))?,
            ),
        ];
        let owner = nova_sync::local_store()?;
        let dev = nova_sync::local_device()?;
        let mut store = owner.lock().unwrap();
        let _serial = profiles::WRITE_SERIAL.lock().unwrap();
        let revision_owner = profiles::ProfileStore::capture();
        let _revision = revision_owner.writing();
        if store
            .record("profile_deletions", &profiles::current_id())
            .is_some_and(|r| !r.is_deleted())
        {
            return Err(storage::Error::new(
                storage::ErrorKind::Schema,
                "profile has been deleted",
            )
            .into());
        }
        // Stage the complete action away from the live owner. A failed save
        // must not leave a package selection queued for a later background retry.
        let mut candidate = store.clone();
        let mut changed = false;
        for (domain, records) in domains {
            changed |= nova_sync::prepare_snapshot(
                &mut candidate,
                dev,
                &profile_domain(domain),
                &records,
                None,
                applying(),
                false,
            )?;
        }
        candidate.queue_extra(&profiles::storage_key("addons"), Some(addon_raw));
        candidate.queue_extra(
            &profiles::storage_key(addon_packages::KEY),
            Some(package_raw),
        );
        nova_sync::publish(&mut store, candidate, |candidate| candidate.save())?;
        drop(store);
        if changed && !applying() {
            nova_sync::request_local_sync();
        }
        Ok(())
    };
    commit().map_err(|e| e.to_string())
}

/// Push the Continue Watching hide map (`id -> hidden_at` unix secs). A key
/// that disappears (resumed, or pruned once progress moves past it) is
/// tombstoned by `sync_records`, so "show it again" propagates mesh-wide too.
pub(crate) fn notify_continue_hidden(map: &HashMap<String, u64>) {
    let records = map
        .iter()
        .map(|(id, at)| (id.clone(), at.to_string(), *at))
        .collect();
    sync_records(DOMAIN_CONTINUE_HIDDEN, records);
}

/// Merge one episode's progress across the mesh (`local` = ours, `remote` =
/// the store's LWW winner). Plain record-LWW would let a stale unwatched
/// record clobber a watched one, so this reconciles field-by-field:
///
/// * An explicit unwatch on the newer side wins wholesale: unwatch zeroes
///   the position and stamps `unwatched_at_secs`, so it is distinguishable
///   from a stale record that merely never reached the end.
/// * Otherwise `watched` sticks: either side watched → watched, with the
///   watched side's position/duration (a coherent triple, never a mix).
/// * Both unwatched → plain recency (LWW): deliberate rewinds survive.
/// * `play_count` takes the max (monotonic, no double-count on re-sync);
///   `updated_at_secs` takes the max (Continue ordering follows activity).
/// * `None` local passes the remote record through.
///
/// The watch/unwatch paths keep the `unwatched_at_secs` invariant that makes
/// this sound: setting watched always clears it, unwatch always stamps it.
/// Ties go to local (stable, no flapping between identical merges).
#[cfg(test)]
pub(crate) fn merge_progress(
    local: Option<&EpisodeProgress>,
    remote: &EpisodeProgress,
) -> EpisodeProgress {
    let Some(local) = local else {
        return remote.clone();
    };
    let (newer, older) = if local.updated_at_secs >= remote.updated_at_secs {
        (local, remote)
    } else {
        (remote, local)
    };
    let play_count = newer.play_count.max(older.play_count);
    if !newer.watched && newer.unwatched_at_secs > older.unwatched_at_secs {
        let mut merged = newer.clone();
        merged.play_count = play_count;
        return merged;
    }
    if newer.watched || older.watched {
        let base = if newer.watched { newer } else { older };
        let mut merged = base.clone();
        merged.watched = true;
        merged.play_count = play_count;
        merged.updated_at_secs = newer.updated_at_secs;
        return merged;
    }
    let mut merged = newer.clone();
    merged.play_count = play_count;
    merged
}

pub(crate) fn notify_addons(addons: &[AddonStore]) {
    let mut records: Vec<(String, String, u64)> = addons
        .iter()
        .filter_map(|addon| {
            let entry = SyncedAddon {
                capabilities: addon.capabilities,
                label: addon.label.clone(),
                enabled: addon.enabled,
                configure_ok: None,
            };
            serde_json::to_string(&entry)
                .ok()
                .map(|json| (addon.url.clone(), json, 0))
        })
        .collect();
    // Order is inherently whole-value (a reordered list has no meaningful
    // per-item merge), so it syncs as one LWW record: concurrent reorders on
    // two devices resolve to whichever happened last. The key can't collide
    // with an addon record (those are keyed by URL).
    records.push(addon_order_record(addons));
    sync_records(DOMAIN_ADDONS, records);
}

/// The `order` record for `DOMAIN_ADDONS`: the installed URL list, whole-value
/// LWW. Unknown URLs sort after the listed ones (see `sort_by_order`).
pub(crate) const ADDON_ORDER_KEY: &str = "order";

pub(crate) fn addon_order_record(addons: &[AddonStore]) -> (String, String, u64) {
    let urls: Vec<&str> = addons.iter().map(|a| a.url.as_str()).collect();
    let json = serde_json::to_string(&urls).unwrap_or_else(|_| "[]".to_string());
    (ADDON_ORDER_KEY.to_string(), json, 0)
}

/// Convergent merge of two live addon `order` records (the record policy's
/// `merge_value`). The newer list stays authoritative for every URL it names;
/// URLs only the older list names are slotted in next to their neighbours
/// there. Without this, a new device's shorter list (its defaults, or addons
/// installed before pairing) won as whole-value LWW and every device lost the
/// user's long-standing order. Removed addons may linger in the list; only
/// installed URLs are ever ordered by it. `None` falls back to LWW.
pub(crate) fn merge_addon_order_records(
    local: &nova_sync::Record,
    remote: &nova_sync::Record,
) -> Option<String> {
    let (newer, older) = if remote.version.newer_than(&local.version) {
        (remote, local)
    } else {
        (local, remote)
    };
    let newer: Vec<String> = serde_json::from_str(newer.value.as_deref()?).ok()?;
    let older: Vec<String> = serde_json::from_str(older.value.as_deref()?).ok()?;
    serde_json::to_string(&merge_addon_order(&newer, &older)).ok()
}

pub(crate) fn merge_addon_order(newer: &[String], older: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = Vec::with_capacity(newer.len() + older.len());
    for url in newer {
        if !merged.contains(url) {
            merged.push(url.clone());
        }
    }
    for (i, url) in older.iter().enumerate() {
        if merged.contains(url) {
            continue;
        }
        // After the nearest earlier neighbour already placed, else before the
        // nearest later one, else at the end.
        let after = older[..i]
            .iter()
            .rev()
            .find_map(|prev| merged.iter().position(|m| m == prev))
            .map(|at| at + 1);
        let before = || {
            older[i + 1..]
                .iter()
                .find_map(|next| merged.iter().position(|m| m == next))
        };
        let at = after.or_else(before).unwrap_or(merged.len());
        merged.insert(at, url.clone());
    }
    merged
}

/// Order `current` urls by the synced `order`, placing URLs it does not list
/// by this device's previous `local` order rather than by URL. A winning
/// order written before an addon was installed elsewhere must not reshuffle
/// the addons it does not mention.
pub(crate) fn sort_by_synced_order(
    current: Vec<String>,
    local: &[String],
    order: &[String],
) -> Vec<String> {
    sort_by_order(sort_by_order(current, local), order)
}

/// Order `current` urls by `order` (whole-value LWW): listed URLs first in
/// listed order; anything unknown keeps current relative order at the end.
pub(crate) fn sort_by_order(current: Vec<String>, order: &[String]) -> Vec<String> {
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, url)| (url.as_str(), i))
        .collect();
    let mut indexed: Vec<(usize, String)> = current.into_iter().enumerate().collect();
    indexed.sort_by_key(|(pos, url)| (rank.get(url.as_str()).copied().unwrap_or(usize::MAX), *pos));
    indexed.into_iter().map(|(_, url)| url).collect()
}

/// `CacheSettings` fields that are never synced: device-specific
/// (`android_hwdec`, `desktop_hwdec`, `player_external`, `desktop_external_app`,
/// Android return behavior) or local-only
/// (device-local preferences);
/// `categories` sync as their own domain so concurrent additions union.
const UNSYNCED_SETTINGS_FIELDS: &[&str] = &[
    "android_hwdec",
    "desktop_hwdec",
    "auto_retry_streams",
    "dialogue_boost",
    "loudness_normalization",
    "night_mode",
    "stereo_downmix",
    "player_external",
    "remote_control_enabled",
    "desktop_external_app",
    "android_auto_continue",
    "android_pip_enabled",
    "android_auto_rotate",
    "sync_overrides",
    "categories",
    "library_kind",
];

/// Image-cache controls are interdependent (re-encoding only applies to the
/// chosen format/quality/resolution, and re-encoding rewrites entries
/// under that config), so they sync as one whole record under `settings/cache`
/// with whole-value LWW instead of field-by-field.
const SETTINGS_GROUP_CACHE: &[&str] = &[
    "cache_images",
    "enabled",
    "format",
    "quality",
    "avif_quality",
    "jxl_quality",
    "jxl_lossless_jpeg",
    "detail_poster_max_side",
    "detail_backdrop_max_side",
    "episode_thumbnail_max_side",
    "player_episode_backdrop_max_side",
    "lru_cache_mb",
];

// The migration bit describes this exact layout: a standalone false value
// from an untouched device must never resurrect a deliberately removed row.
const SETTINGS_GROUP_HOME_LAYOUT: &[&str] = &["home_rows", "home_recommendations_migrated"];
const RECOMMENDATION_HIDDEN_PREFIX: &str = "home_recommendation_hidden:";

fn recommendation_hidden_identity(raw: &str) -> Option<String> {
    let (type_, id): (String, String) = serde_json::from_str(raw).ok()?;
    (!type_.is_empty()
        && type_.len() <= 64
        && !type_.chars().any(char::is_control)
        && !id.is_empty()
        && id.len() <= 512
        && !id.chars().any(char::is_control))
    .then(|| watch_history::title_key(&type_, &id))
}

fn union_recommendation_hidden(settings: &mut CacheSettings, records: &[(String, String)]) {
    for (key, raw) in records {
        if let Some(identity) = key.strip_prefix(RECOMMENDATION_HIDDEN_PREFIX) {
            if serde_json::from_str::<bool>(raw).ok() == Some(true)
                && let Some(identity) = recommendation_hidden_identity(identity)
            {
                settings.home_recommendations_hidden.insert(identity);
            }
        } else if key == "home_recommendations_hidden"
            && let Ok(legacy) = serde_json::from_str::<Vec<String>>(raw)
        {
            settings.home_recommendations_hidden.extend(
                legacy
                    .iter()
                    .filter_map(|identity| recommendation_hidden_identity(identity)),
            );
        }
    }
}

/// Settings fields synced as one whole-record blob: `(record key, field names)`.
const SYNCED_SETTINGS_GROUPS: &[(&str, &[&str])] = &[
    ("cache", SETTINGS_GROUP_CACHE),
    ("home_layout", SETTINGS_GROUP_HOME_LAYOUT),
];

/// The group record that carries `field`, if any.
pub(super) fn settings_group_of(field: &str) -> Option<&'static str> {
    SYNCED_SETTINGS_GROUPS
        .iter()
        .find(|(_, fields)| fields.contains(&field))
        .map(|(key, _)| *key)
}

/// The field names carried by the group record key `record`, if it is one.
pub(super) fn settings_group_fields(record: &str) -> Option<&'static [&'static str]> {
    SYNCED_SETTINGS_GROUPS
        .iter()
        .find(|(key, _)| *key == record)
        .map(|(_, fields)| *fields)
}

/// Decompose settings into `(record key, json, 0)` records: one per ungrouped
/// top-level field, plus one object-valued record per group. Serializing the
/// struct generically means new fields sync without any wiring.
fn settings_fields(settings: &CacheSettings) -> Vec<(String, String, u64)> {
    let mut migrated = settings.clone();
    stream_filters::migrate_overrides(&mut migrated);
    migrated.normalize_image_cache_policy();
    let settings = &migrated;
    let Ok(raw) = serde_json::to_string(settings) else {
        return Vec::new();
    };
    let old = storage::try_get_str("settings").ok().flatten();
    let raw = preserve_unsupported_settings(old.as_deref(), &raw);
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let mut expanded = serde_json::Value::Object(map);
    stream_filters::flatten_settings(&mut expanded);
    let serde_json::Value::Object(mut map) = expanded else {
        return Vec::new();
    };
    // An unreadable legacy override cannot be split safely. Never publish its
    // effective local subfields as account choices while retaining that policy.
    if settings.sync_overrides.contains_key("stream_filters") {
        for (key, _) in stream_filters::RULE_SCOPES {
            map.remove(*key);
        }
    }
    // Overrides never become account records. The fallback is captured before
    // the override starts; live publication refreshes it from the account store.
    for (field, shared) in &settings.sync_overrides {
        if setting_can_override(field) {
            map.insert(field.clone(), shared.clone());
        }
    }
    let mut out = Vec::new();
    let mut groups: HashMap<&str, serde_json::Map<String, serde_json::Value>> = HashMap::new();
    let migrated_home = map
        .get("home_recommendations_migrated")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    for (name, value) in map {
        if UNSYNCED_SETTINGS_FIELDS.contains(&name.as_str()) {
            continue;
        }
        if name == "home_recommendations_hidden" {
            // Independent grow-only records preserve concurrent dismissals.
            // The profile's materialized settings remain a plain JSON set.
            if let Some(identities) = value.as_array() {
                for identity in identities.iter().filter_map(serde_json::Value::as_str) {
                    if let Some(identity) = recommendation_hidden_identity(identity) {
                        out.push((
                            format!("{RECOMMENDATION_HIDDEN_PREFIX}{identity}"),
                            "true".into(),
                            0,
                        ));
                    }
                }
            }
            continue;
        }
        // Until this layout is edited, retain the legacy row record rather
        // than publishing a new migration decision for an untouched device.
        if SETTINGS_GROUP_HOME_LAYOUT.contains(&name.as_str()) && !migrated_home {
            if name == "home_rows"
                && let Ok(json) = serde_json::to_string(&value)
            {
                out.push((name, json, 0));
            }
            continue;
        }
        match settings_group_of(&name) {
            Some(group) => {
                groups.entry(group).or_default().insert(name, value);
            }
            None => {
                if let Ok(json) = serde_json::to_string(&value) {
                    out.push((name, json, 0));
                }
            }
        }
    }
    for (group, fields) in groups {
        if let Ok(json) = serde_json::to_string(&serde_json::Value::Object(fields)) {
            out.push((group.to_string(), json, 0));
        }
    }
    out
}

/// Override membership is user data, not unknown schema: a removed key must
/// not be resurrected by the recursive forward-compatibility merge.
fn preserve_settings_snapshot(old: Option<&str>, raw: &str) -> String {
    let merged = nova_sync::preserve_unknown(old, raw);
    let (Ok(mut merged), Ok(current)) = (
        serde_json::from_str::<serde_json::Value>(&merged),
        serde_json::from_str::<serde_json::Value>(raw),
    ) else {
        return raw.into();
    };
    merged["sync_overrides"] = current
        .get("sync_overrides")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    merged.to_string()
}

/// Only actual general-setting fields may opt out of sync.
pub(super) fn setting_can_override(field: &str) -> bool {
    if stream_filters::scope_fields(field).is_some() {
        return true;
    }
    !UNSYNCED_SETTINGS_FIELDS.contains(&field)
        && field != "home_recommendations_migrated"
        && field != "home_recommendations_hidden"
        && serde_json::to_value(CacheSettings::default())
            .ok()
            .is_some_and(|v| v.get(field).is_some())
}

pub(super) fn shared_setting_value(
    records: &[(String, String)],
    field: &str,
) -> Option<serde_json::Value> {
    if stream_filters::scope_fields(field).is_some() {
        if let Some((_, raw)) = records.iter().find(|(name, _)| name == field) {
            return serde_json::from_str(raw).ok();
        }
        let raw = &records.iter().find(|(name, _)| name == "stream_filters")?.1;
        let rules: nova_config::StreamFilterRules = serde_json::from_str(raw).ok()?;
        return stream_filters::scope_value(&serde_json::to_value(rules).ok()?, field);
    }
    if field == "background_style" && !records.iter().any(|(name, _)| name == field) {
        let raw = &records.iter().find(|(name, _)| name == "true_black")?.1;
        return serde_json::from_str::<bool>(raw)
            .ok()
            .map(|black| serde_json::json!(nova_config::BackgroundStyle::from_true_black(black)));
    }
    let key = settings_group_of(field).unwrap_or(field);
    let record = records.iter().find(|(name, _)| name == key);
    // Pre-recommendation peers store Home rows independently. The new record
    // wins when present; fallback keeps their saved layout available to the
    // existing per-device override control during migration.
    let raw = &record
        .or_else(|| {
            (key == "home_layout")
                .then(|| records.iter().find(|(name, _)| name == field))
                .flatten()
        })?
        .1;
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    if settings_group_of(field).is_some() && record.is_some() {
        value.get(field).cloned()
    } else {
        Some(value)
    }
}

pub(super) fn account_setting_records() -> Vec<(String, String)> {
    projection_store()
        .map(|engine| engine.records(DOMAIN_SETTINGS))
        .unwrap_or_default()
}

fn live_settings_fields(settings: &CacheSettings) -> Vec<(String, String, u64)> {
    let records = account_setting_records();
    settings_fields_for_records(settings, &records)
}

fn settings_fields_for_records(
    settings: &CacheSettings,
    records: &[(String, String)],
) -> Vec<(String, String, u64)> {
    let mut shared = settings.clone();
    stream_filters::migrate_overrides(&mut shared);
    retain_migrated_home_layout(&mut shared, records);
    // A full publication can precede UI projection of received records. Never
    // interpret a stale snapshot's missing identity as an unhide operation.
    union_recommendation_hidden(&mut shared, records);
    for (field, fallback) in &mut shared.sync_overrides {
        if let Some(latest) = shared_setting_value(records, field) {
            *fallback = latest;
        }
    }
    if shared.sync_overrides.contains_key("home_rows") {
        // A local-only layout edit also changes its local migration bit.
        // Publish the account layout's migration decision with its fallback.
        shared.home_recommendations_migrated =
            shared_setting_value(records, "home_recommendations_migrated")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
    }
    settings_fields(&shared)
}

fn retain_migrated_home_layout(settings: &mut CacheSettings, records: &[(String, String)]) {
    if !settings.home_recommendations_migrated
        && shared_setting_value(records, "home_recommendations_migrated")
            .and_then(|value| value.as_bool())
            == Some(true)
        && let Some(rows) = shared_setting_value(records, "home_rows")
            .and_then(|value| serde_json::from_value(value).ok())
    {
        // An untouched snapshot must neither overwrite nor tombstone the
        // migrated group already received by this device's record store.
        settings.home_rows = rows;
        settings.home_recommendations_migrated = true;
    }
}

/// Rebuild settings by overlaying records onto `base` (the local settings).
/// A group record replaces every field it carries, so the group moves as one
/// LWW value. Device-specific fields always keep the local value; unknown
/// fields are ignored by serde, so a newer peer can add settings safely.
/// Category membership is synced, but the order is this device's: keep the
/// local order, drop removed categories and append new ones. Rebuilding the
/// list from the (sorted) records would alphabetize the user's tabs.
fn merge_category_order(categories: &mut Vec<String>, members: impl IntoIterator<Item = String>) {
    let members: BTreeSet<String> = members.into_iter().collect();
    categories.retain(|name| members.contains(name));
    let retained: BTreeSet<String> = categories.iter().cloned().collect();
    categories.extend(members.into_iter().filter(|name| !retained.contains(name)));
}

fn merge_settings_fields(base: &CacheSettings, fields: &[(String, String)]) -> CacheSettings {
    let mut migrated = base.clone();
    stream_filters::migrate_overrides(&mut migrated);
    migrated.normalize_image_cache_policy();
    let base = &migrated;
    let serde_json::Value::Object(mut map) = stream_filters::settings_value(base) else {
        return base.clone();
    };
    let has_home_layout = fields.iter().any(|(name, _)| name == "home_layout");
    for (name, json) in fields {
        if UNSYNCED_SETTINGS_FIELDS.contains(&name.as_str()) {
            continue;
        }
        if name == "stream_filters" {
            // Independent records always win, regardless of record order. The
            // legacy aggregate remains a read fallback for older peers.
            if let Ok(rules) = serde_json::from_str::<nova_config::StreamFilterRules>(json) {
                let rules = serde_json::to_value(rules).unwrap();
                for (key, _) in stream_filters::RULE_SCOPES {
                    if !fields.iter().any(|(name, _)| name.as_str() == *key)
                        && let Some(value) = stream_filters::scope_value(&rules, key)
                    {
                        map.insert((*key).into(), value);
                    }
                }
            }
            continue;
        }
        if name == "home_recommendations_hidden" || name.starts_with(RECOMMENDATION_HIDDEN_PREFIX) {
            continue;
        }
        if has_home_layout && SETTINGS_GROUP_HOME_LAYOUT.contains(&name.as_str()) {
            continue;
        }
        if name == "home_layout" {
            if let Ok(serde_json::Value::Object(group)) = serde_json::from_str(json)
                && SETTINGS_GROUP_HOME_LAYOUT
                    .iter()
                    .all(|field| group.contains_key(*field))
            {
                let mut trial = map.clone();
                for field in SETTINGS_GROUP_HOME_LAYOUT {
                    trial.insert((*field).into(), group[*field].clone());
                }
                if stream_filters::settings_from_value(serde_json::Value::Object(trial.clone()))
                    .is_ok()
                {
                    map = trial;
                    for field in SETTINGS_GROUP_HOME_LAYOUT {
                        allow_setting_field(field);
                    }
                } else {
                    for field in SETTINGS_GROUP_HOME_LAYOUT {
                        protect_setting_field(field, group[*field].clone());
                    }
                    storage::report(storage::Error::new(
                        storage::ErrorKind::Schema,
                        "unsupported synced Home layout retained in record store",
                    ));
                }
            }
            continue;
        }
        // New style records take precedence over the retired boolean, even
        // when record iteration order differs between paired devices.
        if name == "true_black" {
            if !fields.iter().any(|(key, _)| key == "background_style")
                && let Ok(black) = serde_json::from_str::<bool>(json)
            {
                map.insert(
                    "background_style".into(),
                    serde_json::json!(nova_config::BackgroundStyle::from_true_black(black)),
                );
            }
            continue;
        }
        if let Some(allowed) = settings_group_fields(name) {
            if let Ok(serde_json::Value::Object(mut group)) =
                serde_json::from_str::<serde_json::Value>(json)
            {
                // Older peers grouped `downscale` in this record. The local
                // settings object already contains the new field, so make
                // the old group's migration explicit before overlaying it.
                if !group.contains_key("player_episode_backdrop_max_side")
                    && group.get("downscale").and_then(serde_json::Value::as_bool) == Some(true)
                {
                    group.insert(
                        "player_episode_backdrop_max_side".into(),
                        serde_json::json!(1024),
                    );
                }
                for (field, value) in group {
                    if allowed.contains(&field.as_str()) {
                        let mut trial = map.clone();
                        trial.insert(field.clone(), value.clone());
                        if stream_filters::settings_from_value(serde_json::Value::Object(
                            trial.clone(),
                        ))
                        .is_ok()
                        {
                            map = trial;
                            allow_setting_field(&field);
                        } else {
                            protect_setting_field(&field, value);
                            storage::report(storage::Error::new(
                                storage::ErrorKind::Schema,
                                "unsupported synced settings field retained in record store",
                            ));
                        }
                    }
                }
            }
        } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
            let mut trial = map.clone();
            trial.insert(name.clone(), value.clone());
            if stream_filters::settings_from_value(serde_json::Value::Object(trial.clone())).is_ok()
            {
                map = trial;
                allow_setting_field(name);
            } else {
                protect_setting_field(name, value);
                storage::report(storage::Error::new(
                    storage::ErrorKind::Schema,
                    "unsupported synced settings field retained in record store",
                ));
            }
        }
    }
    let local = stream_filters::settings_value(base);
    let mut overrides = base.sync_overrides.clone();
    if overrides.contains_key("stream_filters") {
        // An unsupported legacy baseline still owns the whole local policy.
        // Keep its values isolated until a future version can split it safely.
        for (key, _) in stream_filters::RULE_SCOPES {
            if let Some(value) = local.get(*key) {
                map.insert((*key).into(), value.clone());
            }
        }
    }
    for (field, baseline) in &mut overrides {
        if !setting_can_override(field) {
            continue;
        }
        if let Some(shared) = shared_setting_value(fields, field) {
            let mut trial = local.clone();
            trial[field] = shared.clone();
            if stream_filters::settings_from_value(trial).is_ok() {
                *baseline = shared;
            }
        }
        if let Some(effective) = local.get(field) {
            map.insert(field.clone(), effective.clone());
        }
    }
    if overrides.contains_key("home_rows") {
        map.insert(
            "home_recommendations_migrated".into(),
            serde_json::json!(base.home_recommendations_migrated),
        );
    }
    map.insert(
        "sync_overrides".into(),
        serde_json::to_value(overrides).unwrap_or_default(),
    );
    let mut merged: CacheSettings =
        stream_filters::settings_from_value(serde_json::Value::Object(map))
            .unwrap_or_else(|_| base.clone());
    union_recommendation_hidden(&mut merged, fields);
    // Device-specific fields are never taken from the remote record.
    merged.android_hwdec = base.android_hwdec;
    merged.desktop_hwdec = base.desktop_hwdec;
    merged.player_external = base.player_external;
    merged.remote_control_enabled = base.remote_control_enabled;
    merged.desktop_external_app = base.desktop_external_app;
    merged
}

pub(crate) fn notify_settings(settings: &CacheSettings) {
    if !writable_key("settings") {
        return;
    }
    // A live allocation emits only its actual edits. The synchronous API still
    // returns after the durable commit; detached/headless callers retain their
    // ordinary full-snapshot behavior.
    if !applying()
        && let Some(captured) = settings::capture_local_settings(settings)
    {
        if let Err(error) =
            captured.save::<CacheSettings>(&profiles::ProfileStore::capture(), "settings")
        {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
        return;
    }
    // Independent settings sync per field so concurrent edits on different
    // devices union; the cache group syncs as one coupled record (see above).
    // `sync_records` tombstones any live settings key that is no longer
    // emitted, which retires the legacy whole-blob `core` key automatically.
    sync_records(DOMAIN_SETTINGS, live_settings_fields(settings));
    let categories = settings
        .categories
        .iter()
        .map(|name| (name.clone(), "1".to_string(), 0))
        .collect();
    sync_records(DOMAIN_CATEGORY, categories);
}

pub(crate) fn notify_setting_choice(field: &str, settings: &CacheSettings) {
    if !profiles::writable(&profiles::current_id()) {
        return;
    }
    if settings.sync_overrides.contains_key(field) {
        return;
    }
    let key = settings_group_of(field).unwrap_or(field);
    let records = live_settings_fields(settings)
        .into_iter()
        .filter(|(k, _, _)| {
            if field == "home_recommendations_hidden" {
                k.starts_with(RECOMMENDATION_HIDDEN_PREFIX)
            } else {
                k == key
            }
        })
        .collect::<Vec<_>>();
    if !records.is_empty() {
        let result = (|| -> nova_sync::Result<()> {
            let dev = nova_sync::local_device()?;
            let owner = nova_sync::local_store()?;
            let mut store = owner.lock().unwrap();
            for (key, value, _) in records {
                let value = nova_sync::preserve_unknown(
                    store
                        .record(&profile_domain(DOMAIN_SETTINGS), &key)
                        .and_then(|r| r.value.as_deref()),
                    &value,
                );
                store.set(&profile_domain(DOMAIN_SETTINGS), &key, Some(value), 0, dev);
            }
            store.save()
        })();
        if let Err(e) = result {
            storage::report(storage::Error::new(storage::ErrorKind::Transaction, e));
        }
    }
}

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

fn seed_stored_profiles() -> nova_sync::Result<()> {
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
pub(super) fn prepare_activation_storage(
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

pub(super) fn prepare_activation_aliases(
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

fn invalid_projection_record(domain: &str, key: &str) -> storage::Error {
    let fingerprint = key.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    storage::Error::new(
        storage::ErrorKind::Schema,
        format!("invalid sync projection in {domain}; key fingerprint {fingerprint:016x}"),
    )
}

fn decode_projection_record<T: serde::de::DeserializeOwned>(
    domain: &str,
    key: &str,
    raw: &str,
) -> nova_sync::Result<T> {
    serde_json::from_str(raw).map_err(|_| invalid_projection_record(domain, key).into())
}

fn persist_projection_snapshot(domain: &str, key: &str, raw: &str) -> nova_sync::Result<()> {
    persist_sync_snapshot(key, raw, false)
        .map_err(|_| invalid_projection_record(domain, key).into())
}

pub(super) fn validate_synced_addon_url(url: &str) -> nova_sync::Result<()> {
    Addon::new(url)
        .map(|_| ())
        .map_err(|_| invalid_projection_record(DOMAIN_ADDONS, url).into())
}

fn decode_addon_inventory(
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

fn projected_map<T: serde::de::DeserializeOwned + Serialize>(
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

fn projected_activity(records: &[(String, String)]) -> nova_sync::Result<String> {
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
fn project_inactive_profile(id: &str, domain: &str, base: &str) -> nova_sync::Result<()> {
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
pub(super) fn project_headless_profile(owner: &profiles::ProfileStore) -> nova_sync::Result<()> {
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
pub(super) fn resolve_progress_alias_groups(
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

pub(super) fn prepare_playback_defaults(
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

impl Bridge {
    /// Push all current local state into the sync store. Called once at
    /// startup/after enabling; a no-op for records that already match.
    pub(super) fn sync_seed(&self) {
        // Check the durable baseline before cloning/serializing large histories.
        // Local writes already commit snapshots atomically with sync records.
        for (key, domain) in [
            (last_stream::FAMILY_KEY, last_stream::FAMILY_DOMAIN),
            (release_reminders::KEY, release_reminders::DOMAIN),
            (super::profile_policy::KEY, super::profile_policy::DOMAIN),
            (bookmarks::BOOKMARKS_KEY, activity_sync::BOOKMARKS),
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
        ] {
            let result = (|| -> nova_sync::Result<()> {
                if storage::try_get_str(&format!("sync:baseline:{}", profile_domain(domain)))?
                    .is_some()
                {
                    return Ok(());
                }
                let state = self.shared.lock().unwrap();
                let raw = match key {
                    release_reminders::KEY => {
                        storage::try_get_str(key)?.unwrap_or_else(|| "{}".into())
                    }
                    last_stream::FAMILY_KEY | super::profile_policy::KEY => {
                        // An absent policy has no local edit; an absent family
                        // snapshot still awaits its cache-file migration. Do not
                        // fabricate defaults which overwrite either source.
                        let Some(raw) = storage::try_get_str(key)? else {
                            return Ok(());
                        };
                        raw
                    }
                    bookmarks::BOOKMARKS_KEY => {
                        storage::try_get_str(key)?.unwrap_or_else(|| "{}".into())
                    }
                    plugin_settings::KEY | addon_packages::KEY => {
                        storage::try_get_str(key)?.unwrap_or_else(|| "{}".into())
                    }
                    "library" => serde_json::to_string(&state.entries)?,
                    "episode_progress" => serde_json::to_string(&state.progress)?,
                    PREFERENCES_KEY => serde_json::to_string(
                        &read_json::<HashMap<String, PreferenceValue>>(PREFERENCES_KEY)
                            .unwrap_or_default(),
                    )?,
                    "continue_hidden" => serde_json::to_string(&state.continue_hidden)?,
                    "addons" => serde_json::to_string(
                        &state
                            .installed
                            .iter()
                            .map(|a| AddonStore {
                                capabilities: nova_providers::provider_capabilities(&a.url),
                                url: a.url.clone(),
                                enabled: a.enabled,
                                configure_ok: a.configure_ok,
                                label: a.label.clone(),
                            })
                            .collect::<Vec<_>>(),
                    )?,
                    "settings" => serde_json::to_string(&state.cache_settings)?,
                    watch_history::HIDDEN_KEY => serde_json::to_string(
                        &read_json::<HashMap<String, u64>>(key).unwrap_or_default(),
                    )?,
                    VIEWING_ACTIVITY_KEY => serde_json::to_string(&read_viewing_activity())?,
                    NEW_EPISODES_HIDDEN_KEY => serde_json::to_string(
                        &read_json::<HashMap<String, Vec<String>>>(key).unwrap_or_default(),
                    )?,
                    _ => unreachable!(),
                };
                drop(state);
                persist_sync_snapshot(key, &raw, true)
            })();
            if let Err(e) = result {
                storage::report(storage::Error::new(storage::ErrorKind::Transaction, e));
            }
        }
        if let Err(error) = seed_stored_profiles() {
            storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
        // Covers the unscoped compatibility owner too; the queue deduplicates
        // an active owner already visited by seed_stored_profiles.
        activity_sync::seed_sessions_background(profiles::ProfileStore::capture());
    }

    /// Upgrade an existing settings baseline with newly supported defaults.
    pub(super) fn seed_playback_default_settings(&self) {
        let settings = self.shared.lock().unwrap().cache_settings.clone();
        match prepare_playback_defaults(&settings) {
            Ok(settings) => {
                self.shared.lock().unwrap().cache_settings = settings.clone();
                self.install_applied_settings(&settings);
                set_active_cache_settings(settings);
            }
            Err(error) => {
                storage::report(storage::Error::new(storage::ErrorKind::Transaction, error))
            }
        }
    }

    /// Older apps acknowledge unfamiliar domains without materializing them.
    /// Import a stored preference domain when upgrading such a device.
    pub(super) fn restore_playback_preferences_schema(&self) {
        if storage::try_get_str(last_stream::FAMILY_KEY)
            .ok()
            .flatten()
            .is_none()
            && projection_store()
                .is_some_and(|store| !store.records(last_stream::FAMILY_DOMAIN).is_empty())
        {
            self.sync_apply_inner(vec![last_stream::FAMILY_DOMAIN.into()], false);
        }
        if storage::try_get_str(PREFERENCES_KEY)
            .ok()
            .flatten()
            .is_none()
            && projection_store()
                .is_some_and(|store| !store.records(DOMAIN_PLAYBACK_PREFERENCES).is_empty())
        {
            self.sync_apply_inner(vec![DOMAIN_PLAYBACK_PREFERENCES.into()], false);
        }
    }

    pub(super) fn replay_sync_projection(&self) {
        if !persistence::has_ordered_writer() {
            self.replay_sync_projection_inner(true);
            return;
        }
        {
            let mut state = self.sync_projection.lock().unwrap();
            if state.closed {
                return;
            }
            state.replay_pending = true;
            state.error = None;
            persistence::retry_ordered_head();
        }
        self.start_sync_projection();
    }

    /// Restore unapplied headless changes before deriving the first UI models.
    pub(super) fn restore_sync_projection(&self) {
        self.replay_sync_projection_inner(false);
    }

    fn replay_sync_projection_inner(&self, publish_models: bool) {
        if let Ok(owner) = nova_sync::local_store() {
            let pending = {
                let mut store = owner.lock().unwrap();
                if let Err(e) = store.save() {
                    storage::report(storage::Error::new(storage::ErrorKind::Transaction, e));
                    return;
                }
                store.pending_domains()
            };
            if !pending.is_empty() {
                self.sync_apply_inner(pending, publish_models);
            }
        }
    }

    /// Apply remote records for the given domains. Runs on the UI thread.
    pub(super) fn sync_apply(&self, domains: Vec<String>) {
        if !persistence::has_ordered_writer() {
            self.sync_apply_inner(domains, true);
            return;
        }
        if domains.is_empty() {
            return;
        }
        {
            let mut state = self.sync_projection.lock().unwrap();
            if state.closed {
                return;
            }
            for domain in domains {
                if state.latest.len() < 64 || state.latest.contains(&domain) {
                    state.latest.insert(domain);
                } else {
                    state.replay_pending = true;
                }
                // Excess domain IDs remain durably pending; no admitted edit or
                // acknowledgment is fabricated when the latest set is full.
            }
            state.error = None;
            // A newly durable retirement must wake a previously failed owner
            // head before this account-wide operation waits behind it.
            persistence::retry_ordered_head();
        }
        self.start_sync_projection();
    }
    /// Existing operation-specific worker/headless callers require durable
    /// completion before retiring their import marker.
    pub(super) fn sync_apply_synchronously(&self, domains: Vec<String>) {
        self.sync_apply_inner(domains, true);
    }

    fn sync_apply_inner(&self, domains: Vec<String>, publish_models: bool) {
        if domains.is_empty() {
            return;
        }
        // Reconcile retirement before waiting on the ordered writer: a late
        // snapshot for a remotely deleted profile must be discarded rather
        // than keep this account-wide queue blocked behind a schema error.
        if domains
            .iter()
            .any(|domain| matches!(domain.as_str(), "profiles" | "profile_deletions"))
            && let Err(error) = profiles::list()
        {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
            return;
        }
        if let Err(error) = persistence::flush() {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
            return;
        }
        // Flush a slider edit before projecting a remote snapshot; independent
        // fields then merge in the record owner instead of losing the local edit.
        self.flush_playback_preferences(true);
        if domains
            .iter()
            .any(|domain| matches!(domain.as_str(), "profiles" | "profile_deletions"))
        {
            self.refresh_profiles();
        }
        let active = profiles::current_id();
        let deleted_profiles: HashSet<String> = nova_sync::local_store()
            .ok()
            .map(|owner| {
                owner
                    .lock()
                    .unwrap()
                    .records("profile_deletions")
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect()
            })
            .unwrap_or_default();
        let mut active_domains = Vec::new();
        for domain in domains {
            if let Some((id, base)) = nova_sync::parse_profile_domain(&domain) {
                if !profiles::valid_id(id) {
                    // Kept and relayed as an opaque row, never projected.
                    continue;
                }
                if id != active || deleted_profiles.contains(id) || profile_policy::entry_blocked()
                {
                    if let Err(error) = project_inactive_profile(id, &domain, base) {
                        storage::report(storage::Error::new(
                            storage::ErrorKind::Transaction,
                            error,
                        ));
                    }
                    continue;
                }
                active_domains.push(base.to_string());
            } else {
                active_domains.push(domain);
            }
        }
        let domains = active_domains;
        let mut library_changed = false;
        let mut models_changed = false;
        let _guard = ApplyingGuard::new();
        let image_revision = image_settings_revision();
        let peers_changed = domains.iter().any(|d| d == nova_sync::DOMAIN_PEERS);
        for domain in domains {
            let activity_guard = io::projection_guard(VIEWING_ACTIVITY_KEY);
            let basis = nova_sync::local_store()
                .ok()
                .and_then(|s| s.lock().unwrap().domain_digest(&profile_domain(&domain)));
            let projected = (|| -> nova_sync::Result<bool> {
                match domain.as_str() {
                    smart_offline::DOMAIN => {
                        if let Err(error) = project_inactive_profile(
                            &active,
                            &profile_domain(smart_offline::DOMAIN),
                            smart_offline::DOMAIN,
                        ) {
                            storage::report(storage::Error::new(
                                storage::ErrorKind::Transaction,
                                error,
                            ));
                            return Ok(false);
                        }
                        smart_offline::trigger();
                        if publish_models {
                            self.refresh_smart_offline_if_shown();
                        }
                    }
                    release_reminders::DOMAIN => {
                        self.sync_apply_json_map::<release_reminders::Subscription>(
                            release_reminders::DOMAIN,
                            release_reminders::KEY,
                        )?;
                        if publish_models {
                            self.reconcile_release_reminders();
                        }
                    }
                    super::profile_policy::DOMAIN => {
                        if let Err(error) = project_inactive_profile(
                            &active,
                            &profile_domain(super::profile_policy::DOMAIN),
                            super::profile_policy::DOMAIN,
                        ) {
                            storage::report(storage::Error::new(
                                storage::ErrorKind::Transaction,
                                error,
                            ));
                            return Ok(false);
                        }
                        self.profile_policy_changed();
                    }
                    watch_queue::ITEMS | watch_queue::ORDER | watch_queue::CURSOR => {
                        match nova_sync::local_store().and_then(|owner| {
                            watch_queue::snapshot(
                                &owner.lock().unwrap(),
                                &profiles::ProfileStore::capture(),
                            )
                        }) {
                            Ok(raw) => {
                                if let Err(error) =
                                    persist_sync_snapshot(watch_queue::KEY, &raw, false)
                                {
                                    storage::report(storage::Error::new(
                                        storage::ErrorKind::Transaction,
                                        error,
                                    ));
                                    return Ok(false);
                                }
                                self.shared.lock().unwrap().watch_queue.entries = None;
                                if publish_models {
                                    self.refresh_watch_queue();
                                }
                            }
                            Err(error) => {
                                storage::report(storage::Error::new(
                                    storage::ErrorKind::Schema,
                                    error,
                                ));
                                return Ok(false);
                            }
                        }
                    }
                    activity_sync::BOOKMARKS => {
                        let result = (|| -> nova_sync::Result<()> {
                            let handle = nova_sync::local_store()?;
                            let records = handle
                                .lock()
                                .unwrap()
                                .records(&profile_domain(activity_sync::BOOKMARKS));
                            let raw = activity_sync::bookmark_snapshot(&records)?;
                            persist_sync_snapshot(bookmarks::BOOKMARKS_KEY, &raw, false)
                        })();
                        if let Err(error) = result {
                            storage::report(storage::Error::new(storage::ErrorKind::Schema, error));
                            return Ok(false);
                        }
                        if publish_models {
                            self.refresh_bookmarks();
                            self.reload_scene_bookmarks();
                        }
                    }
                    activity_sync::STATS => {
                        self.reload_synced_viewing_journal();
                        // The worker acknowledges its captured digest after the
                        // complete archive projection commits successfully.
                        return Ok(false);
                    }
                    stremio::DOMAIN => {
                        self.stremio_wake();
                        return Ok(false);
                    }
                    list_services::DOMAIN => {
                        self.list_services_wake();
                        return Ok(false);
                    }
                    DOMAIN_LIBRARY => self.sync_apply_library()?,
                    DOMAIN_PROGRESS => self.sync_apply_progress()?,
                    DOMAIN_PLAYBACK_PREFERENCES => self.sync_apply_json_map::<PreferenceValue>(
                        DOMAIN_PLAYBACK_PREFERENCES,
                        PREFERENCES_KEY,
                    )?,
                    last_stream::FAMILY_DOMAIN => {
                        self.sync_apply_json_map::<serde_json::Value>(
                            last_stream::FAMILY_DOMAIN,
                            last_stream::FAMILY_KEY,
                        )?;
                        self.last_stream.invalidate_owner(&profiles::current_id());
                    }
                    DOMAIN_LAST_STREAM => {
                        if let Err(error) = self.project_last_stream_choice() {
                            storage::report(storage::Error::new(storage::ErrorKind::Schema, error));
                            return Ok(false);
                        }
                        if publish_models
                            && self.app().is_some_and(|app| app.get_stream_selector_open())
                        {
                            self.apply_stream_filter();
                        }
                    }
                    DOMAIN_VIEWING_ACTIVITY => self.sync_apply_viewing_activity()?,
                    DOMAIN_NEW_EPISODES_HIDDEN => self.sync_apply_new_episodes_hidden()?,
                    DOMAIN_HISTORY_HIDDEN => self.sync_apply_json_map::<u64>(
                        DOMAIN_HISTORY_HIDDEN,
                        watch_history::HIDDEN_KEY,
                    )?,
                    DOMAIN_ADDONS => self.sync_apply_addons()?,
                    DOMAIN_PACKAGES => {
                        let result = (|| -> Result<(), String> {
                            let Some(store) = projection_store() else {
                                return Ok(());
                            };
                            let records: std::collections::BTreeMap<String, serde_json::Value> =
                                store
                                    .records(DOMAIN_PACKAGES)
                                    .into_iter()
                                    .map(|(url, raw)| {
                                        serde_json::from_str(&raw)
                                            .map(|value| (url, value))
                                            .map_err(|e| e.to_string())
                                    })
                                    .collect::<Result<_, _>>()?;
                            let raw = serde_json::to_string(&records).map_err(|e| e.to_string())?;
                            addon_packages::project(self, &raw)
                        })();
                        if let Err(error) = result {
                            storage::report(storage::Error::new(storage::ErrorKind::Schema, error));
                            return Ok(false);
                        }
                    }
                    DOMAIN_PLUGIN_SETTINGS => {
                        let result = (|| -> nova_sync::Result<()> {
                            let Some(store) = projection_store() else {
                                return Ok(());
                            };
                            nova_providers::plugin_settings::apply_settings_projection(|| {
                                let values = plugin_settings::project(
                                    store.records(DOMAIN_PLUGIN_SETTINGS),
                                )?;
                                serde_json::to_string(&values).map_err(|error| {
                                    nova_providers::ProviderHostError(error.to_string())
                                })
                            })
                            .map_err(|e| storage::Error::new(storage::ErrorKind::Schema, e))?;
                            if publish_models
                                && let Some(app) =
                                    self.app().filter(|app| app.get_addon_config_open())
                            {
                                self.refresh_plugin_settings_ui(&app.get_addon_config_url());
                            }
                            Ok(())
                        })();
                        if let Err(error) = result {
                            storage::report(storage::Error::new(
                                storage::ErrorKind::Transaction,
                                error,
                            ));
                            return Ok(false);
                        }
                    }
                    DOMAIN_SETTINGS | DOMAIN_CATEGORY => {
                        self.sync_apply_settings(publish_models)?
                    }
                    DOMAIN_CONTINUE_HIDDEN => self.sync_apply_continue_hidden()?,
                    nova_tracking::peer::TRACKING_DOMAIN => {
                        // The actor commits tracking state/credentials and acknowledges
                        // the captured digest only after its asynchronous apply succeeds.
                        self.tracking_sync_apply();
                        return Ok(false);
                    }
                    nova_tracking::TRACKING_COMPLETION_DOMAIN => {
                        self.tracking_completion_sync_apply();
                        return Ok(false);
                    }
                    _ => {}
                }
                Ok(true)
            })();
            match projected {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
                    continue;
                }
            }
            library_changed |= domain == DOMAIN_LIBRARY;
            models_changed |= matches!(
                domain.as_str(),
                DOMAIN_LIBRARY
                    | DOMAIN_PROGRESS
                    | DOMAIN_CONTINUE_HIDDEN
                    | DOMAIN_VIEWING_ACTIVITY
                    | DOMAIN_NEW_EPISODES_HIDDEN
                    | DOMAIN_HISTORY_HIDDEN
                    | DOMAIN_SETTINGS
                    | DOMAIN_CATEGORY
            );
            if let (Ok(owner), Some(basis)) = (nova_sync::local_store(), basis) {
                let acknowledged = (|| -> nova_sync::Result<()> {
                    let mut live = owner.lock().unwrap();
                    nova_sync::stage_with(
                        &mut live,
                        |staged| staged.mark_projected(&profile_domain(&domain), &basis),
                        |_| Ok(()),
                    )?;
                    if domain == DOMAIN_VIEWING_ACTIVITY
                        && live.domain_digest(&profile_domain(&domain)).as_ref() == Some(&basis)
                    {
                        io::projection_acknowledged(VIEWING_ACTIVITY_KEY, activity_guard);
                    }
                    Ok(())
                })();
                if let Err(e) = acknowledged {
                    storage::report(storage::Error::new(storage::ErrorKind::Transaction, e));
                } else if tracing::enabled!(target: "nova_sync::projection", tracing::Level::DEBUG)
                {
                    let revision = basis.values().fold(nova_sync::Hlc::default(), |clock, v| {
                        let next = v.hlc();
                        if next.newer_than(clock) { next } else { clock }
                    });
                    tracing::debug!(target: "nova_sync::projection", basis_ms = revision.physical_ms,
                        basis_counter = revision.counter, record_count = basis.len(), "projection finished");
                }
            }
        }
        addon_packages::reconcile(self);
        // Publish once after the whole batch, so every surface sees the same
        // merged state. Startup publishes its initial models after this replay.
        if publish_models && models_changed {
            self.sync_reconcile_progress_aliases();
            if library_changed {
                self.apply_library_to_ui();
            }
            self.apply_episode_rows();
            self.refresh_library_progress_ui();
        }
        if publish_models {
            self.refresh_remote_artwork_if_revision_changed(image_revision);
        }
        if peers_changed {
            // The mesh grew or shrank: refresh the list and immediately run a
            // pass so newly learned devices are dialed now. `Notify` coalesces
            // these, so calling it directly cannot storm.
            self.sync_status_to_ui();
            if let Some(engine) = nova_sync::engine() {
                // A peer removed us from its sync: say so instead of silently
                // dropping it from the list.
                if let Some(name) = engine.take_removed_notice() {
                    let name = if name.trim().is_empty() {
                        None
                    } else {
                        Some(name)
                    };
                    self.set_sync_notice(SyncNotice::RemovedFromSync(name));
                }
                engine.sync_now();
            }
        }
    }

    /// Remote recipe edits can arrive while any page is open. Rebuild its
    /// request identities once after the batch, before old workers deliver;
    /// progress-only batches retain their lightweight projection path.
    pub(super) fn refresh_remote_artwork_if_revision_changed(&self, previous_revision: u64) {
        if previous_revision == image_settings_revision() {
            return;
        }
        let Some(app) = self.app() else { return };
        if app.get_show_calendar() {
            self.apply_calendar_to_ui();
        }
        if app.get_show_downloads() {
            self.refresh_downloads_page();
        }
        if app.get_modal_visible() {
            self.apply_season_cards();
            self.refresh_episode_rows();
            let urls = self.shared.lock().unwrap().modal_item.as_ref().map(|item| {
                (
                    item.id.clone(),
                    item.poster_url.clone(),
                    item.background_url.clone(),
                )
            });
            self.load_current_detail_logo();
            if let Some((id, poster, backdrop)) = urls {
                if !poster.is_empty() {
                    self.load_detail_poster(poster, id.clone());
                }
                if !backdrop.is_empty() {
                    self.load_detail_backdrop(backdrop, id);
                }
            }
        }
    }

    fn sync_apply_library(&self) -> nova_sync::Result<()> {
        let owner = nova_sync::local_store()?;
        let mut entries: Vec<LibraryEntry> = {
            let live = owner.lock().unwrap();
            // Migration validates and rewrites only this disposable view. The
            // writer repeats migration against the latest locked commit basis.
            let mut candidate = live.clone();
            migrate_library_keys(&mut candidate, &profile_domain(DOMAIN_LIBRARY))?;
            candidate
                .records(&profile_domain(DOMAIN_LIBRARY))
                .into_iter()
                .map(|(key, raw)| decode_projection_record(DOMAIN_LIBRARY, &key, &raw))
                .collect::<nova_sync::Result<_>>()?
        };
        entries.sort_by(|a, b| {
            a.added_at_secs
                .cmp(&b.added_at_secs)
                .then_with(|| a.id.cmp(&b.id))
        });
        persist_projection_snapshot(DOMAIN_LIBRARY, "library", &serde_json::to_string(&entries)?)?;
        self.shared.lock().unwrap().entries = entries;
        Ok(())
    }

    fn sync_apply_new_episodes_hidden(&self) -> nova_sync::Result<()> {
        self.sync_apply_json_map::<Vec<String>>(DOMAIN_NEW_EPISODES_HIDDEN, NEW_EPISODES_HIDDEN_KEY)
    }

    fn sync_apply_viewing_activity(&self) -> nova_sync::Result<()> {
        let engine = projection_store()
            .ok_or_else(|| invalid_projection_record(DOMAIN_VIEWING_ACTIVITY, "store"))?;
        let raw = projected_activity(&engine.records(DOMAIN_VIEWING_ACTIVITY))?;
        persist_projection_snapshot(DOMAIN_VIEWING_ACTIVITY, VIEWING_ACTIVITY_KEY, &raw)
    }

    fn sync_apply_json_map<T: serde::de::DeserializeOwned + Serialize>(
        &self,
        domain: &str,
        key: &str,
    ) -> nova_sync::Result<()> {
        let engine =
            projection_store().ok_or_else(|| invalid_projection_record(domain, "store"))?;
        let values = engine
            .records(domain)
            .into_iter()
            .map(|(id, raw)| {
                decode_projection_record::<T>(domain, &id, &raw).map(|value| (id, value))
            })
            .collect::<nova_sync::Result<HashMap<_, _>>>()?;
        persist_projection_snapshot(domain, key, &serde_json::to_string(&values)?)
    }

    fn sync_apply_progress(&self) -> nova_sync::Result<()> {
        let engine = projection_store()
            .ok_or_else(|| invalid_projection_record(DOMAIN_PROGRESS, "store"))?;
        let progress = engine
            .records(DOMAIN_PROGRESS)
            .into_iter()
            .map(|(id, raw)| {
                decode_projection_record::<EpisodeProgress>(DOMAIN_PROGRESS, &id, &raw)
                    .map(|value| (id, value))
            })
            .collect::<nova_sync::Result<HashMap<_, _>>>()?;
        persist_projection_snapshot(
            DOMAIN_PROGRESS,
            EPISODE_PROGRESS_KEY,
            &serde_json::to_string(&progress)?,
        )?;
        self.shared.lock().unwrap().progress = progress;
        Ok(())
    }

    /// Metadata caches can retain different native IDs on different devices.
    /// Materialize proven aliases through the same action registers used by
    /// sync, rather than inventing another watched action or guessing by S/E.
    pub(super) fn sync_reconcile_progress_aliases(&self) -> bool {
        let (identities, progress_keys) = {
            let state = self.shared.lock().unwrap();
            if state.progress.is_empty() {
                return false;
            }
            let mut identities = state
                .entries
                .iter()
                .filter(|entry| entry.type_ != "movie")
                .map(|entry| (entry.type_.clone(), entry.id.clone()))
                .collect::<HashSet<_>>();
            if let Some(item) = state
                .modal_item
                .as_ref()
                .filter(|item| item.type_ != "movie")
            {
                identities.insert((item.type_.clone(), item.id.clone()));
            }
            let progress_keys = state
                .progress
                .values()
                .map(|row| (row.series_id.clone(), row.episode_id.clone()))
                .collect::<Vec<_>>();
            (identities, progress_keys)
        };
        let inventories = identities.into_iter().map(|(media_type, series_id)| {
            let videos = read_episodes_cache_for(&media_type, &series_id).unwrap_or_default();
            media_identity::TitleInventory {
                media_type,
                series_id,
                videos,
            }
        });
        let index = media_identity::IdentityIndex::with_progress(inventories, progress_keys);
        if index.progress_groups.is_empty() {
            return false;
        }
        // A local watch/unwatch queued before metadata arrived must be visible
        // to the resolver. Ordinary playback saves remain asynchronous.
        if let Err(error) = persistence::flush() {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
            return false;
        }
        let Ok(owner) = nova_sync::local_store() else {
            return false;
        };
        let changes = resolve_progress_alias_groups(
            &owner.lock().unwrap(),
            &profile_domain(DOMAIN_PROGRESS),
            &index,
        );
        let snapshot = {
            let mut state = self.shared.lock().unwrap();
            let mut changed = false;
            for (key, progress) in changes {
                if state.progress.get(&key) != Some(&progress) {
                    state.progress.insert(key, progress);
                    changed = true;
                }
            }
            changed.then(|| state.progress.clone())
        };
        let Some(snapshot) = snapshot else {
            return false;
        };
        // Advance the materialized baseline as a projection. A later unrelated
        // checkpoint must not publish this view as a synthetic watched action.
        let _guard = ApplyingGuard::new();
        write_progress_map(&snapshot);
        true
    }

    /// Apply remote Continue Watching removals. The store already resolved
    /// per-key LWW, so its live records replace ours (a key the store
    /// tombstoned — resumed elsewhere, or pruned — disappears from ours too).
    /// A key the user removed while sync was off has no store record at all:
    /// that one is kept and published, exactly like `progress`.
    fn sync_apply_continue_hidden(&self) -> nova_sync::Result<()> {
        let engine = projection_store()
            .ok_or_else(|| invalid_projection_record(DOMAIN_CONTINUE_HIDDEN, "store"))?;
        let map = engine
            .records(DOMAIN_CONTINUE_HIDDEN)
            .into_iter()
            .map(|(id, raw)| {
                decode_projection_record::<u64>(DOMAIN_CONTINUE_HIDDEN, &id, &raw)
                    .map(|value| (id, value))
            })
            .collect::<nova_sync::Result<HashMap<_, _>>>()?;
        persist_projection_snapshot(
            DOMAIN_CONTINUE_HIDDEN,
            "continue_hidden",
            &serde_json::to_string(&map)?,
        )?;
        self.shared.lock().unwrap().continue_hidden = map;
        Ok(())
    }

    fn sync_apply_addons(&self) -> nova_sync::Result<()> {
        let engine =
            projection_store().ok_or_else(|| invalid_projection_record(DOMAIN_ADDONS, "store"))?;
        let live = engine.records(DOMAIN_ADDONS);
        let (desired, order) = decode_addon_inventory(&live)?;
        let prepared = self.prepare_synced_addons(desired, order)?;
        persist_projection_snapshot(
            DOMAIN_ADDONS,
            "addons",
            &serde_json::to_string(&prepared.snapshot)?,
        )?;
        self.publish_synced_addons(prepared);
        Ok(())
    }

    fn sync_apply_settings(&self, publish_models: bool) -> nova_sync::Result<()> {
        let engine = projection_store()
            .ok_or_else(|| invalid_projection_record(DOMAIN_SETTINGS, "store"))?;
        let local = self.shared.lock().unwrap().cache_settings.clone();
        let mut settings = merge_settings_fields(&local, &engine.records(DOMAIN_SETTINGS));
        merge_category_order(
            &mut settings.categories,
            engine
                .records(DOMAIN_CATEGORY)
                .into_iter()
                .map(|(name, _)| name),
        );

        persist_projection_snapshot(
            DOMAIN_SETTINGS,
            "settings",
            &serde_json::to_string(&settings)?,
        )?;
        {
            self.shared.lock().unwrap().cache_settings = settings.clone();
        }
        self.install_applied_settings(&settings);
        set_active_cache_settings(settings.clone());
        self.tracking_completion_preferences(settings.completion_rating_prompts_enabled);
        if publish_models {
            self.settings_to_ui();
            if local.include_specials_in_progress != settings.include_specials_in_progress
                || local.title_progress != settings.title_progress
            {
                self.refresh_progress_scope_ui();
                self.apply_episode_rows();
                self.apply_season_cards();
                self.request_progress_projection();
                release_reminders::cancel_profile_notifications(
                    profiles::ProfileStore::capture().id(),
                );
            }
            if local.spoiler_protection != settings.spoiler_protection
                || local.show_unwatched_thumbs != settings.show_unwatched_thumbs
            {
                if settings.spoiler_protection {
                    release_reminders::cancel_profile_notifications(
                        profiles::ProfileStore::capture().id(),
                    );
                }
                self.refresh_spoiler_presentation();
            }
        }
        Ok(())
    }
}

/// Only fresh, one-to-one metadata proof may join histories. Caption/number
/// matches and stale or multiply claimed aliases are deliberately ignored.
pub(super) fn episode_progress_alias_groups(videos: &[Video]) -> Vec<(String, Vec<String>)> {
    let groups = videos
        .iter()
        .map(|video| {
            let mut ids = confirmed_episode_stream_ids(video);
            ids.push(video.id.clone());
            ids.sort();
            ids.dedup();
            (video.id.clone(), ids)
        })
        .collect::<Vec<_>>();
    let mut claims: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (native, ids) in &groups {
        for id in ids {
            claims.entry(id).or_default().insert(native);
        }
    }
    groups
        .iter()
        .filter_map(|(native, ids)| {
            let ids = ids
                .iter()
                .filter(|id| claims[id.as_str()].len() == 1)
                .cloned()
                .collect::<Vec<_>>();
            (ids.len() > 1 && ids.contains(native)).then(|| (native.clone(), ids))
        })
        .collect()
}

/// One-time backfill of [`LibraryEntry::added_at_secs`] for entries saved
/// before sync existed, using their saved order (sub-second-safe: distinct
/// ascending values). Returns true when anything changed.
pub(crate) fn backfill_added_at(entries: &mut [LibraryEntry]) -> bool {
    let mut changed = false;
    for (i, entry) in entries.iter_mut().enumerate() {
        if entry.added_at_secs == 0 {
            entry.added_at_secs = i as u64 + 1;
            changed = true;
        }
    }
    changed
}

#[cfg(any(test, all(target_os = "android", not(feature = "desktop"))))]
pub(super) fn retire_sync_request(current: &AtomicU64, owned: u64) {
    if owned != 0 {
        let _ = current.compare_exchange(owned, owned + 1, Ordering::AcqRel, Ordering::Acquire);
    }
}

#[cfg(any(test, all(target_os = "android", not(feature = "desktop"))))]
fn release_sync_request(current: u64, requested: u64, explicitly_disabled: bool) -> bool {
    current == requested || explicitly_disabled
}

/// Start the sync engine (startup or Settings toggle-on). No-op when already
/// running.
impl Bridge {
    pub(super) fn start_sync(&self) {
        ensure_device_name();
        #[cfg(feature = "desktop")]
        {
            if let Some(engine) = nova_sync::engine() {
                self.attach_sync(engine);
                return;
            }
            if self.sync_starting.swap(true, Ordering::AcqRel) {
                return;
            }
            let generation = self.sync_start_generation.fetch_add(1, Ordering::AcqRel) + 1;
            let b = self.clone();
            std::thread::spawn(move || {
                let result = nova_sync::SyncEngine::setup();
                let _ = profiles::invoke_account(move || {
                    if b.sync_start_generation.load(Ordering::Acquire) != generation {
                        // Runtime teardown can wait for worker shutdown too.
                        std::thread::spawn(move || drop(result));
                        return;
                    }
                    b.sync_starting.store(false, Ordering::Release);
                    if !nova_sync::read_settings().enabled || b.app().is_none() {
                        std::thread::spawn(move || drop(result));
                        return;
                    }
                    match result {
                        Ok(engine) => {
                            if nova_sync::engine().is_none() {
                                nova_sync::install(engine);
                            } else {
                                std::thread::spawn(move || drop(engine));
                            }
                            if let Some(engine) = nova_sync::engine() {
                                b.attach_sync(engine);
                            }
                        }
                        Err(e) => {
                            tracing::error!(target: "nova_sync::app", error = %format_args!("{e:#}"), "could not start sync");
                            b.sync_status_to_ui();
                        }
                    }
                });
            });
        }
        #[cfg(all(target_os = "android", not(feature = "desktop")))]
        self.start_sync_android(false);
        #[cfg(not(any(feature = "desktop", target_os = "android")))]
        match nova_sync::foreground_engine() {
            Ok(engine) => self.attach_sync(engine),
            Err(e) => {
                tracing::error!(target: "nova_sync::app", error = %format_args!("{e:#}"), "could not start sync");
                self.sync_status_to_ui();
            }
        }
    }

    #[cfg(all(target_os = "android", not(feature = "desktop")))]
    fn start_sync_android(&self, restart: bool) {
        if restart {
            self.sync_restart_needed.store(true, Ordering::Release);
        }
        if self.sync_starting.swap(true, Ordering::AcqRel) {
            return;
        }
        let generation = self.sync_start_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.sync_owned_generation
            .store(generation, Ordering::Release);
        let b = self.clone();
        std::thread::spawn(move || {
            let valid = || {
                b.sync_start_generation.load(Ordering::Acquire) == generation
                    && nova_sync::read_settings().enabled
            };
            let restart = b.sync_restart_needed.load(Ordering::Acquire);
            let result = nova_sync::foreground_engine_guarded(valid, restart);
            let _ = profiles::invoke_account(move || {
                if b.sync_start_generation.load(Ordering::Acquire) != generation {
                    std::thread::spawn(move || drop(result));
                    return;
                }
                b.sync_starting.store(false, Ordering::Release);
                if !nova_sync::read_settings().enabled || b.app().is_none() {
                    std::thread::spawn(move || drop(result));
                    return;
                }
                match result {
                    Ok(Some(engine)) => {
                        b.sync_restart_needed.store(false, Ordering::Release);
                        b.attach_sync(engine);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::error!(target: "nova_sync::app", error = %format_args!("{e:#}"), "could not start sync");
                        b.sync_status_to_ui();
                    }
                }
            });
        });
    }

    fn attach_sync(&self, engine: Arc<nova_sync::SyncEngine>) {
        self.attach_playback_service(&engine);
        // Remote changes arrive on the tokio runtime thread; marshal
        // them onto the UI thread before touching app state.
        let b = self.clone();
        engine.set_on_remote(std::sync::Arc::new(move |domains| {
            let b = b.clone();
            let _ = profiles::invoke_account(move || b.sync_apply(domains));
        }));
        // Pairing events (requests + completions) likewise marshal.
        let b = self.clone();
        engine.set_pair_callback(std::sync::Arc::new(move |event| {
            let b = b.clone();
            let _ = profiles::invoke_account(move || b.sync_pair_event(event));
        }));
        // Keep the Android periodic job in step with the enable +
        // background flags: it runs a bounded pass with no Activity.
        #[cfg(target_os = "android")]
        crate::app::android_bg::set_periodic_sync(nova_sync::read_settings().background_enabled);
        self.replay_sync_projection();
        self.sync_status_to_ui();
        if let Some(engine) = nova_sync::engine() {
            engine.sync_now();
        }
    }

    /// Stop the sync engine and drop its endpoint.
    pub(super) fn stop_sync(&self) {
        self.remote_disconnect();
        {
            let mut state = self.shared.lock().unwrap();
            for cancel in state.package_fetches.values() {
                cancel.store(true, Ordering::Release);
            }
            state.package_fetches.clear();
        }
        #[cfg(feature = "desktop")]
        {
            self.sync_start_generation.fetch_add(1, Ordering::AcqRel);
            self.sync_starting.store(false, Ordering::Release);
        }
        #[cfg(all(target_os = "android", not(feature = "desktop")))]
        let generation = {
            let generation = self.sync_start_generation.fetch_add(1, Ordering::AcqRel) + 1;
            self.sync_owned_generation
                .store(generation, Ordering::Release);
            self.sync_starting.store(false, Ordering::Release);
            generation
        };
        #[cfg(target_os = "android")]
        crate::app::android_bg::set_periodic_sync(false);
        #[cfg(all(target_os = "android", not(feature = "desktop")))]
        {
            let current = self.sync_start_generation.clone();
            std::thread::spawn(move || {
                nova_sync::uninstall_guarded(|| {
                    release_sync_request(
                        current.load(Ordering::Acquire),
                        generation,
                        nova_sync::settings_explicitly_disabled(),
                    )
                });
            });
        }
        #[cfg(not(all(target_os = "android", not(feature = "desktop"))))]
        nova_sync::uninstall();
        if let Some(app) = self.app() {
            app.set_remote_has_playing_devices(false);
            app.set_remote_has_ready_devices(false);
            app.set_remote_devices(Default::default());
        }
        self.sync_status_to_ui();
    }
}

impl Bridge {
    /// Refresh the Settings → Sync readout from the engine (enable flag,
    /// identity, peers, status line).
    pub(super) fn sync_status_to_ui(&self) {
        addon_packages::reconcile(self);
        let Some(app) = self.app() else {
            return;
        };
        let settings = nova_sync::read_settings();
        app.set_persistence_failed(storage::last_error().is_some());
        app.set_sync_enabled(settings.enabled);
        app.set_sync_device_name(SharedString::from(&settings.device_name));
        app.set_sync_pair_confirm(settings.require_confirmation);
        app.set_sync_local_discovery(settings.enable_local_discovery);
        app.set_sync_interval_index(sync_interval_index(settings.interval_secs));
        app.set_sync_background(settings.background_enabled);
        self.refresh_sync_inspector();
        match nova_sync::engine() {
            Some(engine) => {
                let names = engine.peer_names();
                let status = engine.status();
                let peers: Vec<SyncPeer> = engine
                    .peers()
                    .into_iter()
                    .map(|id| {
                        let name = names.get(&id).cloned().unwrap_or_default();
                        // Mesh-wide freshness: our direct ack or anyone's
                        // sighting, whichever is newer.
                        let mut last_seen = match engine.peer_last_seen(&id) {
                            Some(secs) => text::last_connected(&format_ago(secs)),
                            None => text::tr("Never connected").to_string(),
                        };
                        if let Some(attempt) = status.peer_attempts.get(&id) {
                            if attempt.in_flight {
                                last_seen = if attempt.last_error.as_deref()
                                    == Some("peer worker exceeded its attempt deadline")
                                {
                                    text::peer_retry(0)
                                } else {
                                    text::tr("Syncing…").to_string()
                                };
                            } else if attempt.last_error.is_some() {
                                let retry = attempt.retry_after_secs.saturating_sub(
                                    now_secs().saturating_sub(attempt.last_result_secs),
                                );
                                last_seen = text::peer_retry(retry);
                            }
                        }
                        SyncPeer {
                            id: id.into(),
                            name: name.into(),
                            last_seen: last_seen.into(),
                        }
                    })
                    .collect();
                let invites: Vec<SyncInvite> = engine
                    .invites()
                    .into_iter()
                    .map(|invite| SyncInvite {
                        id: invite.id.into(),
                    })
                    .collect();
                app.set_sync_identity(SharedString::from(engine.identity()));
                app.set_sync_peers(Rc::new(VecModel::from(peers)).into());
                app.set_sync_invites(Rc::new(VecModel::from(invites)).into());
                app.set_sync_status(SharedString::from(sync_status_with_packages(
                    &engine.status(),
                    addon_packages::sync_status(self),
                )));
            }
            None => {
                app.set_sync_identity(SharedString::default());
                app.set_sync_peers(Rc::new(VecModel::from(Vec::<SyncPeer>::new())).into());
                app.set_sync_invites(Rc::new(VecModel::from(Vec::<SyncInvite>::new())).into());
                app.set_sync_status(SharedString::default());
            }
        }
    }

    fn set_sync_notice(&self, notice: SyncNotice) {
        let rendered = notice.render();
        *self.account.sync_link_notice.lock().unwrap() = Some(notice);
        if let Some(app) = self.app() {
            app.set_sync_link_notice(SharedString::from(rendered));
        }
    }

    /// Re-render the latest one-off sync notice using the selected language.
    pub(super) fn refresh_sync_link_notice(&self) {
        let notice = self.account.sync_link_notice.lock().unwrap().clone();
        if let (Some(notice), Some(app)) = (notice, self.app()) {
            app.set_sync_link_notice(SharedString::from(notice.render()));
        }
    }

    /// Settings → Sync: the enable toggle flipped. Persists the flag and
    /// starts/stops the engine.
    pub(super) fn sync_set_enabled(&self, enabled: bool) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.enabled = enabled;
        nova_sync::write_settings(&settings);
        if enabled {
            self.start_sync();
        } else {
            self.stop_sync();
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: add a peer by endpoint id, then sync immediately.
    pub(super) fn sync_add_peer(&self, id: &str) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(app) = self.app() {
            app.set_sync_peer_input(SharedString::default());
        }
        if let Some(engine) = nova_sync::engine() {
            if let Err(e) = engine.add_peer(id) {
                crate::web_log(&format!("nova sync: {e}"));
            } else {
                engine.sync_now();
            }
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: remove a peer by its endpoint id.
    pub(super) fn sync_remove_peer(&self, id: &str) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            engine.remove_peer(id);
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: "Sync now".
    pub(super) fn sync_now(&self) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            addon_packages::retry_pending(self);
            engine.sync_now();
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: copy this device's endpoint id (best effort).
    pub(super) fn sync_copy_identity(&self) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            copy_to_clipboard(&engine.identity());
        }
    }

    /// Pairing event from the engine (UI thread).
    pub(super) fn sync_pair_event(&self, event: nova_sync::PairEvent) {
        match event {
            nova_sync::PairEvent::Incoming(pair) => {
                if let Some(app) = self.app() {
                    app.set_sync_pair_prompt_id(SharedString::from(pair.id));
                    app.set_sync_pair_prompt_name(SharedString::from(pair.name));
                    app.set_sync_pair_prompt_code(SharedString::from(pair.code));
                    app.set_sync_pair_prompt_visible(true);
                }
            }
            nova_sync::PairEvent::Paired { name } => {
                if let Some(app) = self.app() {
                    app.set_sync_pair_prompt_visible(false);
                    app.set_sync_join_input(SharedString::default());
                    app.set_sync_invite_ticket(SharedString::default());
                    app.set_sync_invite_qr(Image::default());
                }
                self.set_sync_notice(SyncNotice::PairedWith(name));
                self.sync_status_to_ui();
                // Spread the new device to the rest of the mesh.
                fan_out();
            }
        }
    }

    /// Settings → Sync: accept or reject an incoming pairing request.
    pub(super) fn sync_respond_pair(&self, id: &str, accept: bool) {
        if accept && !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            engine.respond_pair(id, accept);
        }
        if let Some(app) = self.app() {
            app.set_sync_pair_prompt_visible(false);
        }
    }

    /// Settings → Sync: the device-name override changed.
    pub(super) fn sync_device_name_edited(&self, name: &str) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.device_name = name.trim().to_string();
        nova_sync::write_settings(&settings);
    }

    /// Settings → Sync: the "ask before accepting" toggle flipped.
    pub(super) fn sync_pair_confirm_changed(&self, confirm: bool) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.require_confirmation = confirm;
        nova_sync::write_settings(&settings);
    }

    /// Settings → Sync: the "local network discovery" toggle flipped.
    /// Endpoint builder options are fixed at bind time, so restart the
    /// engine for the change to take effect.
    pub(super) fn sync_local_discovery_changed(&self, enabled: bool) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.enable_local_discovery = enabled;
        nova_sync::write_settings(&settings);
        if settings.enabled {
            // Invalidate setup in flight too: discovery is fixed at bind time.
            self.stop_sync();
            #[cfg(all(target_os = "android", not(feature = "desktop")))]
            self.start_sync_android(true);
            #[cfg(not(all(target_os = "android", not(feature = "desktop"))))]
            self.start_sync();
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: the auto-sync interval preset picked. The background
    /// loop re-reads the interval every few seconds, so no restart is needed.
    pub(super) fn sync_interval_picked(&self, index: i32) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.interval_secs = sync_interval_preset(index);
        nova_sync::write_settings(&settings);
        self.sync_status_to_ui();
    }

    /// Settings → Sync: the "background sync" toggle flipped. Schedules or
    /// cancels the Android periodic job; no engine restart needed.
    pub(super) fn sync_background_changed(&self, enabled: bool) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.background_enabled = enabled;
        nova_sync::write_settings(&settings);
        #[cfg(target_os = "android")]
        crate::app::android_bg::set_periodic_sync(settings.enabled && settings.background_enabled);
        self.sync_status_to_ui();
    }

    /// Settings → Sync: create an invite and show its ticket.
    pub(super) fn sync_create_invite(&self) {
        if !self.require_profile_management() {
            return;
        }
        let Some(engine) = nova_sync::engine() else {
            return;
        };
        match engine.create_invite() {
            Ok(ticket) => {
                if let Some(app) = self.app() {
                    app.set_sync_invite_qr(invite_qr_image(&ticket).unwrap_or_default());
                    app.set_sync_invite_ticket(SharedString::from(&ticket));
                }
                self.set_sync_notice(SyncNotice::Fixed(
                    "Invite ready — share the code; it expires in 15 minutes.",
                ));
            }
            Err(e) => {
                self.set_sync_notice(SyncNotice::CouldNotCreateInvite(e.to_string()));
            }
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: revoke an outstanding invite by its short id.
    pub(super) fn sync_cancel_invite(&self, id: &str) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            engine.cancel_invite(id);
        }
        // The displayed ticket (if any) may be the one just revoked.
        if let Some(app) = self.app() {
            app.set_sync_invite_ticket(SharedString::default());
            app.set_sync_invite_qr(Image::default());
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: copy an invite ticket.
    pub(super) fn sync_copy_ticket(&self, ticket: &str) {
        if !self.require_profile_management() {
            return;
        }
        copy_to_clipboard(ticket);
    }

    /// Settings → Sync: join another device with an invite ticket.
    pub(super) fn sync_join_invite(&self, ticket: &str) {
        if !self.require_profile_management() {
            return;
        }
        let Some(engine) = nova_sync::engine() else {
            return;
        };
        let result = engine.join_invite(ticket);
        if let Some(app) = self.app() {
            app.set_sync_join_input(SharedString::default());
            match result {
                Ok(()) => {
                    self.set_sync_notice(SyncNotice::Fixed("Connecting to the other device…"))
                }
                Err(e) => self.set_sync_notice(SyncNotice::InvalidInvite(e.to_string())),
            }
        }
    }

    /// Settings → Sync: open the camera QR scanner (Android only). The scanner
    /// decodes a ticket and calls [`Self::sync_join_invite`] itself, so this
    /// only launches the activity. A no-op on desktop, where the button is
    /// hidden by `sync_qr_scan_available`.
    pub(super) fn sync_scan_qr(&self) {
        if !self.require_profile_management() {
            return;
        }
        #[cfg(target_os = "android")]
        crate::app::android_qr::start_scan();
        #[cfg(not(target_os = "android"))]
        {
            self.set_sync_notice(SyncNotice::Fixed(
                "Camera scanning is available on Android only.",
            ));
        }
    }
}

/// Fill the device name once (auto-detected) if the user hasn't set one.
pub(crate) fn ensure_device_name() {
    let mut settings = nova_sync::read_settings();
    if settings.device_name.trim().is_empty() {
        settings.device_name = detect_device_name();
        nova_sync::write_settings(&settings);
    }
}

/// Best-effort device name: Android model, else the desktop hostname.
fn detect_device_name() -> String {
    #[cfg(target_os = "android")]
    {
        let model = crate::player::device_model();
        if !model.trim().is_empty() {
            return model.trim().to_string();
        }
        return text::tr("Android device").to_string();
    }
    #[cfg(not(target_os = "android"))]
    {
        // `HOSTNAME` is a shell variable: it is usually not exported to an app
        // started from a desktop launcher, and Windows never sets it.
        let os_name = || -> Option<String> {
            #[cfg(windows)]
            {
                std::env::var("COMPUTERNAME").ok()
            }
            #[cfg(target_os = "macos")]
            {
                std::process::Command::new("scutil")
                    .args(["--get", "ComputerName"])
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok())
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                std::fs::read_to_string("/proc/sys/kernel/hostname")
                    .or_else(|_| std::fs::read_to_string("/etc/hostname"))
                    .ok()
            }
        };
        os_name()
            .or_else(|| std::env::var("HOSTNAME").ok())
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Desktop".to_string())
    }
}

/// Timestamp of the last mesh fan-out, for rate limiting.
static LAST_FANOUT: AtomicU64 = AtomicU64::new(0);

/// Ask the engine to sync with all peers, at most once every few seconds, so
/// a newly introduced peer is connected to promptly without sync storms.
fn fan_out() {
    let now = now_secs();
    if now.saturating_sub(LAST_FANOUT.load(Ordering::Relaxed)) < 5 {
        return;
    }
    LAST_FANOUT.store(now, Ordering::Relaxed);
    if let Some(engine) = nova_sync::engine() {
        engine.sync_now();
    }
}

/// Auto-sync interval presets (seconds) for Settings → Sync, used while the
/// app is running. The default 60 s matches `SyncSettings::default`. The
/// closed-app cadence is the fixed JobScheduler job, not this setting.
pub(crate) const SYNC_INTERVAL_PRESETS: &[u64] = &[30, 60, 300, 900];

/// Preset seconds for a segmented-control index (clamped into range).
pub(crate) fn sync_interval_preset(index: i32) -> u64 {
    SYNC_INTERVAL_PRESETS
        .get(index.clamp(0, SYNC_INTERVAL_PRESETS.len() as i32 - 1) as usize)
        .copied()
        .unwrap_or(60)
}

/// Segmented-control index for stored seconds: the nearest preset, so
/// hand-edited values still display sensibly. Ties round up.
pub(crate) fn sync_interval_index(secs: u64) -> i32 {
    let mut best = 0;
    for (i, preset) in SYNC_INTERVAL_PRESETS.iter().enumerate() {
        if secs >= *preset {
            best = i;
        } else {
            // Past the midpoint between `best` and this preset: round up.
            if secs * 2 >= SYNC_INTERVAL_PRESETS[best] + preset {
                best = i;
            }
            break;
        }
    }
    best as i32
}

/// Human-readable status line for Settings → Sync.
fn sync_status_text(status: &nova_sync::SyncStatus) -> String {
    if status.syncing {
        return text::tr("Syncing…").to_string();
    }
    if let Some(err) = &status.last_error {
        return text::last_sync_failed(err);
    }
    if status.last_sync_secs == 0 {
        return if status.peer_count == 0 {
            text::tr("Add a peer to start syncing").to_string()
        } else {
            text::tr("Not synced yet").to_string()
        };
    }
    text::last_synced(&format_ago(status.last_sync_secs))
}

fn sync_status_with_packages(
    status: &nova_sync::SyncStatus,
    packages: addon_packages::PackageSyncStatus,
) -> String {
    if packages.pending == 0 && packages.sending == 0 {
        return sync_status_text(status);
    }
    let mut lines = Vec::new();
    // Retain record errors and active record work. A historical success must
    // not imply that the requested addon code has already been installed.
    if status.syncing || status.last_error.is_some() {
        lines.push(sync_status_text(status));
    } else if status.peer_count == 0 {
        lines.push(text::tr("Add a peer to start syncing").to_string());
    }
    if packages.pending > 0 {
        lines.push(if packages.transferring > 0 {
            text::syncing_addons(packages.pending)
        } else if let Some(secs) = packages.retry_secs {
            text::addon_sync_retry(packages.pending, secs)
        } else {
            text::addon_sync_waiting(packages.pending)
        });
    }
    if packages.sending > 0 {
        lines.push(text::sending_addons(packages.sending));
    }
    lines.join("\n")
}

/// Relative age ("5s ago", "3m ago", "2h ago") of a past unix-secs
/// timestamp. Shared by the status line and the per-peer last-seen labels.
pub(crate) fn format_ago(secs: u64) -> String {
    text::ago(now_secs().saturating_sub(secs))
}

fn activity_records(
    activity: &HashMap<String, ViewingActivity>,
) -> Result<Vec<(String, String, u64)>, serde_json::Error> {
    activity
        .iter()
        .map(|(id, value)| Ok((id.clone(), serde_json::to_string(value)?, 0)))
        .collect()
}

#[cfg(test)]
type HeldProjectionReceipt = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;
#[cfg(test)]
thread_local! {
    static BEFORE_PROJECTION_REPLACEMENT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static HOLD_PROJECTION_RECEIPT: std::cell::RefCell<Option<HeldProjectionReceipt>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn before_projection_replacement() {
    if let Some(hook) = BEFORE_PROJECTION_REPLACEMENT.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

// Profile/sync work shares the retained, bounded persistence writer. The
// coordinator retains one admitted batch and one coalesced set of follow-ups.
// UI state is touched only by its matching publication receipt.
#[derive(Default)]
pub(super) struct ProjectionCoordinator {
    next: u64,
    current: Option<u64>,
    latest: BTreeSet<String>,
    replay_pending: bool,
    scan_after: Option<String>,
    scan_remaining: Option<usize>,
    closed: bool,
    error: Option<String>,
    #[cfg(test)]
    waiting: bool,
    /// Batches prepared again because something else was saving meanwhile.
    #[cfg(test)]
    retried: u64,
    #[cfg(test)]
    last_work: Option<std::sync::Weak<ProjectionWork>>,
}

type ProjectionBasis = BTreeMap<String, nova_sync::Version>;
struct ProjectionInput {
    generation: u64,
    source: profiles::Context,
    owner: profiles::ProfileStore,
    domains: Vec<String>,
    replay_pending: bool,
    scan_after: Option<String>,
    scan_remaining: Option<usize>,
    addons: addon_mgr::AddonProjectionInput,
    packages: addon_packages::PackageProjectionInput,
    provider_packages: Vec<Arc<nova_providers::AddonPackage>>,
    provider_metadata: Vec<nova_providers::MetadataAddon>,
    settings_revision: u64,
    catalog_generation: u64,
    local: Option<profile_actions::OutgoingTransition>,
    preference_edits: HashMap<String, Option<PreferenceValue>>,
    preference_save_at: Option<std::time::Instant>,
    modal_identity: Option<(String, String)>,
}
struct CapturedDomain {
    owner: profiles::ProfileStore,
    domain: String,
    base: String,
    basis: ProjectionBasis,
    baseline: Vec<(String, String, u64)>,
    snapshot: Option<(String, String)>,
    activity_guard: Option<u64>,
    actor: bool,
    semantic: Option<unified_search::PreparedSnapshotChange>,
    retired: bool,
}
#[derive(Default)]
struct LiveProjectionData {
    entries: Option<Vec<LibraryEntry>>,
    progress: Option<HashMap<String, EpisodeProgress>>,
    settings: Option<CacheSettings>,
    continue_hidden: Option<HashMap<String, u64>>,
    addons: Option<addon_mgr::PreparedAddonInventory>,
    packages: Option<BTreeMap<String, addon_packages::PackageDescriptor>>,
    policy: Option<profile_policy::ProfilePolicy>,
}
struct PreparedProjectionBatch {
    domains: Vec<CapturedDomain>,
    live: Mutex<Option<LiveProjectionData>>,
    errors: Vec<String>,
    cleanup: Vec<String>,
    preparation_clock: nova_sync::Hlc,
    addon_publication: bool,
    policy_invalid: bool,
    directory: Option<Vec<profiles::Profile>>,
    scan_after: Option<String>,
    scan_remaining: usize,
    owners: Vec<(profiles::ProfileStore, u64, u64)>,
}
struct ProjectionReceipt {
    batch: Arc<PreparedProjectionBatch>,
    revision: u64,
    clock: nova_sync::Hlc,
    plugins: Mutex<Option<nova_providers::plugin_settings::PreparedPluginSettings>>,
    owners: Vec<(profiles::ProfileStore, u64)>,
    superseded: bool,
}
#[derive(Clone)]
struct ProjectionCommit {
    revision: u64,
    clock: nova_sync::Hlc,
    owners: Vec<(profiles::ProfileStore, u64)>,
}
type ProjectionCallback = Box<dyn FnMut(Result<Arc<ProjectionReceipt>, String>) + Send>;

struct ProjectionWork {
    input: ProjectionInput,
    prepared: Mutex<Option<Arc<PreparedProjectionBatch>>>,
    committed: Mutex<Option<ProjectionCommit>>,
    retry_owners: Mutex<Option<Vec<(profiles::ProfileStore, u64)>>>,
    local_done: AtomicBool,
    local_acknowledged: AtomicBool,
    admission: AtomicU64,
    last_stream_cache: Arc<last_stream::Cache>,
    callback: Mutex<ProjectionCallback>,
    #[cfg(test)]
    before_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    attempts: AtomicU64,
}

fn projection_actor_domain(base: &str) -> bool {
    matches!(
        base,
        activity_sync::STATS
            | stremio::DOMAIN
            | list_services::DOMAIN
            | nova_tracking::peer::TRACKING_DOMAIN
            | nova_tracking::TRACKING_COMPLETION_DOMAIN
    )
}
fn owned_value<T: serde::de::DeserializeOwned + Default>(
    owner: &profiles::ProfileStore,
    key: &str,
) -> nova_sync::Result<T> {
    Ok(owner
        .read(key)?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()?
        .unwrap_or_default())
}

#[cfg(test)]
static PROJECTION_STORE_CLONES: AtomicU64 = AtomicU64::new(0);

impl ProjectionWork {
    fn prepare(&self) -> Result<Arc<PreparedProjectionBatch>, String> {
        if let Some(batch) = self.prepared.lock().unwrap().as_ref() {
            return Ok(batch.clone());
        }
        let handle = nova_sync::local_store().map_err(|error| error.to_string())?;
        let mut requested_domains: BTreeSet<_> = self.input.domains.iter().cloned().collect();
        let mut scan_after = self.input.scan_after.clone();
        let mut scan_remaining = 0;
        if self.input.replay_pending {
            let pending = handle.lock().unwrap().pending_domains();
            let budget = self
                .input
                .scan_remaining
                .unwrap_or(pending.len())
                .min(pending.len());
            let count = 64.min(budget);
            if count > 0 {
                let start = self
                    .input
                    .scan_after
                    .as_ref()
                    .map(|cursor| pending.partition_point(|domain| domain <= cursor))
                    .unwrap_or_default()
                    % pending.len();
                let window: Vec<_> = pending
                    .iter()
                    .cycle()
                    .skip(start)
                    .take(count)
                    .cloned()
                    .collect();
                scan_after = window.last().cloned();
                requested_domains.extend(window);
                scan_remaining = budget - count;
            }
        }
        let directory = if requested_domains
            .iter()
            .any(|domain| matches!(domain.as_str(), "profiles" | "profile_deletions"))
        {
            let mut rows = profiles::list()?;
            if rows.is_empty() {
                profiles::create("Default")?;
                rows = profiles::list()?;
            }
            Some(rows)
        } else {
            None
        };
        let (preparation_clock, mut store) = {
            let store = handle.lock().unwrap();
            if store
                .pending_domains()
                .contains(&self.input.owner.domain(profile_policy::DOMAIN))
            {
                requested_domains.insert(self.input.owner.domain(profile_policy::DOMAIN));
            }
            let snapshot = (!requested_domains.is_empty()).then(|| {
                #[cfg(test)]
                PROJECTION_STORE_CLONES.fetch_add(1, Ordering::Relaxed);
                store.clone()
            });
            (store.clock(), snapshot)
        };
        let mut raw_owners = BTreeMap::from([(
            self.input.owner.id().to_owned(),
            (
                self.input.owner.clone(),
                self.input.owner.revision_token().read(),
            ),
        )]);
        let mut domains = Vec::new();
        let mut live = LiveProjectionData::default();
        let mut errors = Vec::new();
        let mut policy_invalid = match self
            .input
            .owner
            .run(|| profile_policy::load(&self.input.owner))
        {
            Ok(policy) => {
                live.policy = Some(policy);
                false
            }
            Err(_) => {
                errors
                    .push(invalid_projection_record(profile_policy::DOMAIN, "policy").to_string());
                true
            }
        };
        if requested_domains.iter().any(|domain| {
            domain == DOMAIN_LIBRARY || domain == &self.input.owner.domain(DOMAIN_LIBRARY)
        }) {
            requested_domains.insert(self.input.owner.domain(DOMAIN_PROGRESS));
        }
        let mut seen_domains = BTreeSet::new();
        for requested in &requested_domains {
            let store = store
                .as_mut()
                .expect("requested projection captures its Store");
            let (owner, base) = match profiles::parse_domain(requested) {
                Some((id, base)) => (profiles::ProfileStore::for_profile(id), base.to_owned()),
                None if SCOPED_DOMAINS.contains(&requested.as_str()) => {
                    (self.input.owner.clone(), requested.clone())
                }
                None => (profiles::ProfileStore::account(), requested.clone()),
            };
            let domain = match profiles::parse_domain(requested) {
                Some(_) => requested.clone(),
                None => owner.domain(&base),
            };
            if !seen_domains.insert(domain.clone()) {
                continue;
            }
            let Some(basis) = store.domain_digest(&domain) else {
                continue;
            };
            let retired = owner.is_scoped()
                && store
                    .record("profile_deletions", owner.id())
                    .is_some_and(|record| !record.is_deleted());
            let active = owner == self.input.owner;
            raw_owners
                .entry(owner.id().to_owned())
                .or_insert_with(|| (owner.clone(), owner.revision_token().read()));
            if base == DOMAIN_LIBRARY {
                migrate_library_keys(store, &domain).map_err(|error| error.to_string())?;
            }
            let mut domain_live = LiveProjectionData::default();
            let prepared = owner.run(|| -> nova_sync::Result<CapturedDomain> {
                if owner.is_scoped() || SCOPED_DOMAINS.contains(&base.as_str()) {
                    persistence::register_collections();
                }
                let view = &*store;
                let records = view.records(&domain);
                let activity_guard = io::projection_guard(VIEWING_ACTIVITY_KEY);
                let snapshot: Option<(&str, String)> = if retired || projection_actor_domain(&base)
                {
                    None
                } else {
                    match base.as_str() {
                        DOMAIN_LIBRARY => {
                            let mut entries = records
                                .iter()
                                .map(|(key, raw)| {
                                    decode_projection_record::<LibraryEntry>(&base, key, raw)
                                })
                                .collect::<nova_sync::Result<Vec<_>>>()?;
                            entries.sort_by(|a, b| {
                                a.added_at_secs
                                    .cmp(&b.added_at_secs)
                                    .then_with(|| a.id.cmp(&b.id))
                            });
                            if active {
                                domain_live.entries = Some(entries.clone());
                            }
                            Some(("library", serde_json::to_string(&entries)?))
                        }
                        DOMAIN_PROGRESS => {
                            let raw = projected_map::<EpisodeProgress>(&base, &records)?;
                            let mut progress: HashMap<String, EpisodeProgress> =
                                serde_json::from_str(&raw)?;
                            if active && !progress.is_empty() {
                                let mut identities: HashSet<_> = view
                                    .records(&owner.domain(DOMAIN_LIBRARY))
                                    .into_iter()
                                    .filter_map(|(_, raw)| {
                                        serde_json::from_str::<LibraryEntry>(&raw).ok()
                                    })
                                    .filter(|entry| entry.type_ != "movie")
                                    .map(|entry| (entry.type_, entry.id))
                                    .collect();
                                if let Some(identity) = &self.input.modal_identity {
                                    identities.insert(identity.clone());
                                }
                                let inventories =
                                    identities.into_iter().map(|(media_type, series_id)| {
                                        let videos =
                                            read_episodes_cache_for(&media_type, &series_id)
                                                .unwrap_or_default();
                                        media_identity::TitleInventory {
                                            media_type,
                                            series_id,
                                            videos,
                                        }
                                    });
                                let keys = progress
                                    .values()
                                    .map(|row| (row.series_id.clone(), row.episode_id.clone()));
                                let index =
                                    media_identity::IdentityIndex::with_progress(inventories, keys);
                                progress
                                    .extend(resolve_progress_alias_groups(view, &domain, &index));
                            }
                            let raw = serde_json::to_string(&progress)?;
                            if active {
                                domain_live.progress = Some(progress);
                            }
                            Some((EPISODE_PROGRESS_KEY, raw))
                        }
                        DOMAIN_SETTINGS | DOMAIN_CATEGORY => {
                            let old = owner.read("settings")?;
                            let local = match old.as_deref() {
                                Some(raw) => recover_settings(serde_json::from_str(raw)?)
                                    .ok_or_else(|| invalid_projection_record(&base, "settings"))?,
                                None => CacheSettings::default(),
                            };
                            let mut settings = merge_settings_fields(
                                &local,
                                &view.records(&owner.domain(DOMAIN_SETTINGS)),
                            );
                            let members: BTreeSet<_> = view
                                .records(&owner.domain(DOMAIN_CATEGORY))
                                .into_iter()
                                .map(|(name, _)| name)
                                .collect();
                            settings.categories.retain(|name| members.contains(name));
                            let retained: BTreeSet<_> =
                                settings.categories.iter().cloned().collect();
                            settings.categories.extend(
                                members.into_iter().filter(|name| !retained.contains(name)),
                            );
                            let raw = preserve_settings_snapshot(
                                old.as_deref(),
                                &preserve_unsupported_settings(
                                    old.as_deref(),
                                    &serde_json::to_string(&settings)?,
                                ),
                            );
                            if active {
                                domain_live.settings = Some(settings);
                            }
                            Some(("settings", raw))
                        }
                        DOMAIN_ADDONS if active => {
                            let (desired, order) = decode_addon_inventory(&records)?;
                            let persisted = owned_value::<Vec<AddonStore>>(&owner, "addons")?;
                            let configs = persisted
                                .iter()
                                .map(|addon| {
                                    (addon.url.clone(), addon.capabilities.unwrap_or_default())
                                })
                                .collect();
                            let providers = nova_providers::OwnedProviderSnapshot::new(
                                self.input.provider_packages.clone(),
                                configs,
                                self.input.provider_metadata.clone(),
                            );
                            let prepared = providers
                                .with(|| self.input.addons.prepare(desired, order, persisted))?;
                            let raw = serde_json::to_string(&prepared.snapshot)?;
                            domain_live.addons = Some(prepared);
                            Some(("addons", raw))
                        }
                        DOMAIN_ADDONS => {
                            let (mut addons, order) = decode_addon_inventory(&records)?;
                            let local: Vec<String> =
                                owned_value::<Vec<AddonStore>>(&owner, "addons")?
                                    .into_iter()
                                    .map(|addon| addon.url)
                                    .collect();
                            let urls = sort_by_synced_order(
                                addons.iter().map(|addon| addon.url.clone()).collect(),
                                &local,
                                order.as_deref().unwrap_or_default(),
                            );
                            addons
                                .sort_by_key(|addon| urls.iter().position(|url| url == &addon.url));
                            Some(("addons", serde_json::to_string(&addons)?))
                        }
                        DOMAIN_PACKAGES => {
                            let raw = projected_map::<serde_json::Value>(&base, &records)?;
                            let raw = if active {
                                let descriptors = self
                                    .input
                                    .packages
                                    .prepare(&raw)
                                    .map_err(|_| invalid_projection_record(&base, "payload"))?;
                                let raw = serde_json::to_string(&descriptors)?;
                                domain_live.packages = Some(descriptors);
                                raw
                            } else {
                                addon_packages::records(&raw)
                                    .map_err(|_| invalid_projection_record(&base, "payload"))?;
                                raw
                            };
                            Some((addon_packages::KEY, raw))
                        }
                        DOMAIN_PLUGIN_SETTINGS => Some((
                            plugin_settings::KEY,
                            serde_json::to_string(&plugin_settings::project(records.clone())?)?,
                        )),
                        DOMAIN_VIEWING_ACTIVITY => {
                            Some((VIEWING_ACTIVITY_KEY, projected_activity(&records)?))
                        }
                        DOMAIN_NEW_EPISODES_HIDDEN => Some((
                            NEW_EPISODES_HIDDEN_KEY,
                            projected_map::<Vec<String>>(&base, &records)?,
                        )),
                        DOMAIN_HISTORY_HIDDEN => Some((
                            watch_history::HIDDEN_KEY,
                            projected_map::<u64>(&base, &records)?,
                        )),
                        DOMAIN_CONTINUE_HIDDEN => {
                            let raw = projected_map::<u64>(&base, &records)?;
                            if active {
                                domain_live.continue_hidden = Some(serde_json::from_str(&raw)?);
                            }
                            Some((CONTINUE_HIDDEN_KEY, raw))
                        }
                        DOMAIN_PLAYBACK_PREFERENCES => Some((
                            PREFERENCES_KEY,
                            projected_map::<PreferenceValue>(&base, &records)?,
                        )),
                        last_stream::FAMILY_DOMAIN => Some((
                            last_stream::FAMILY_KEY,
                            last_stream::portable_families(&projected_map::<serde_json::Value>(
                                &base, &records,
                            )?)
                            .map_err(|_| invalid_projection_record(&base, "payload"))?,
                        )),
                        smart_offline::DOMAIN => Some((
                            smart_offline::KEY,
                            projected_map::<serde_json::Value>(&base, &records)?,
                        )),
                        release_reminders::DOMAIN => Some((
                            release_reminders::KEY,
                            projected_map::<release_reminders::Subscription>(&base, &records)?,
                        )),
                        profile_policy::DOMAIN => {
                            let raw = records
                                .iter()
                                .find(|(key, _)| key == "policy")
                                .map(|(_, raw)| raw.clone())
                                .unwrap_or_else(|| {
                                    serde_json::to_string(&profile_policy::ProfilePolicy::default())
                                        .unwrap()
                                });
                            let policy: profile_policy::ProfilePolicy = serde_json::from_str(&raw)?;
                            policy
                                .validate()
                                .map_err(|_| invalid_projection_record(&base, "policy"))?;
                            if active {
                                domain_live.policy = Some(policy);
                            }
                            Some((profile_policy::KEY, raw))
                        }
                        watch_queue::ITEMS | watch_queue::ORDER | watch_queue::CURSOR => {
                            Some((watch_queue::KEY, watch_queue::snapshot(view, &owner)?))
                        }
                        activity_sync::BOOKMARKS => Some((
                            bookmarks::BOOKMARKS_KEY,
                            activity_sync::bookmark_snapshot(&records)?,
                        )),
                        _ => None,
                    }
                };
                if let Some((key, _)) = &snapshot
                    && !io::projection_writable_key(key)
                {
                    return Err(invalid_projection_record(&base, key).into());
                }
                let baseline = if let Some((key, raw)) = &snapshot {
                    if *key == "settings" {
                        let effective = recover_settings(serde_json::from_str(raw)?)
                            .ok_or_else(|| invalid_projection_record(&base, "settings"))?;
                        if base == DOMAIN_SETTINGS {
                            settings_fields_for_records(
                                &effective,
                                &view.records(&owner.domain(DOMAIN_SETTINGS)),
                            )
                        } else {
                            effective
                                .categories
                                .into_iter()
                                .map(|name| (name, "1".into(), 0))
                                .collect()
                        }
                    } else {
                        snapshot_domains(key, raw)?
                            .into_iter()
                            .find(|(domain, _)| *domain == base)
                            .map(|(_, records)| records)
                            .unwrap_or_else(|| {
                                records
                                    .iter()
                                    .map(|(key, raw)| (key.clone(), raw.clone(), 0))
                                    .collect()
                            })
                    }
                } else {
                    Vec::new()
                };
                let semantic = snapshot
                    .as_ref()
                    .and_then(|(key, raw)| prepare_snapshot_semantics(key, raw));
                Ok(CapturedDomain {
                    owner: owner.clone(),
                    domain,
                    base: base.clone(),
                    basis,
                    baseline,
                    snapshot: snapshot.map(|(key, raw)| (key.into(), raw)),
                    activity_guard,
                    semantic,
                    actor: projection_actor_domain(&base),
                    retired,
                })
            });
            match prepared {
                Ok(domain) => {
                    if domain_live.entries.is_some() {
                        live.entries = domain_live.entries;
                    }
                    if domain_live.progress.is_some() {
                        live.progress = domain_live.progress;
                    }
                    if domain_live.settings.is_some() {
                        live.settings = domain_live.settings;
                    }
                    if domain_live.continue_hidden.is_some() {
                        live.continue_hidden = domain_live.continue_hidden;
                    }
                    if domain_live.addons.is_some() {
                        live.addons = domain_live.addons;
                    }
                    if domain_live.packages.is_some() {
                        live.packages = domain_live.packages;
                    }
                    if domain_live.policy.is_some() {
                        live.policy = domain_live.policy;
                        policy_invalid = false;
                    }
                    domains.push(domain);
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        let cleanup = live
            .addons
            .as_ref()
            .map(|addons| addons.removed_urls())
            .unwrap_or_default();
        let addon_publication = live.addons.is_some() || live.packages.is_some();
        let batch = Arc::new(PreparedProjectionBatch {
            domains,
            live: Mutex::new(Some(live)),
            errors,
            cleanup,
            preparation_clock,
            addon_publication,
            policy_invalid,
            directory,
            scan_after,
            scan_remaining,
            owners: raw_owners
                .into_values()
                .map(|(owner, before)| {
                    let after = owner.revision_token().read();
                    (owner, before, after)
                })
                .collect(),
        });
        *self.prepared.lock().unwrap() = Some(batch.clone());
        Ok(batch)
    }
    fn commit(&self, batch: &PreparedProjectionBatch) -> Result<Option<ProjectionCommit>, String> {
        if let Some(committed) = self.committed.lock().unwrap().as_ref() {
            return Ok(Some(committed.clone()));
        }
        // Preserve delivery/privacy serialization from persist_sync_snapshot:
        // notification delivery never observes half of a policy/subscription edit.
        let _delivery = batch
            .domains
            .iter()
            .any(|row| {
                row.snapshot.as_ref().is_some_and(|(key, _)| {
                    matches!(key.as_str(), profile_policy::KEY | release_reminders::KEY)
                })
            })
            .then(release_reminders::delivery_guard);
        let handle = nova_sync::local_store().map_err(|error| error.to_string())?;
        let device = nova_sync::local_device().map_err(|error| error.to_string())?;
        let mut live = handle.lock().unwrap();
        let _serial = profiles::WRITE_SERIAL.lock().unwrap();
        let expected = self
            .retry_owners
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| {
                batch
                    .owners
                    .iter()
                    .map(|(owner, _, after)| (owner.clone(), *after))
                    .collect()
            });
        if live.clock() != batch.preparation_clock
            || batch
                .owners
                .iter()
                .any(|(_, before, after)| before != after || before % 2 != 0)
            || expected.iter().any(|(owner, revision)| {
                revision % 2 != 0 || owner.revision_token().read() != *revision
            })
        {
            return Ok(None);
        }
        let mut writing = BTreeSet::new();
        let writes: Vec<_> = batch
            .domains
            .iter()
            .filter(|row| !row.actor && (row.snapshot.is_some() || row.retired))
            .filter(|row| writing.insert(row.owner.id().to_owned()))
            .map(|row| row.owner.writing())
            .collect();
        let mut refreshes = Vec::new();
        let mut written = BTreeSet::new();
        let mut written_rows = Vec::new();
        let mut model_marks = Vec::new();
        let attempt = (|| -> nova_sync::Result<()> {
            // An idle replay still validates policy/owner receipts but has no
            // transaction candidate. Avoid copying the entire history again.
            if batch.domains.is_empty() {
                return Ok(());
            }
            #[cfg(test)]
            PROJECTION_STORE_CLONES.fetch_add(1, Ordering::Relaxed);
            let mut staged = live.clone();
            let mut changed = false;
            for row in &batch.domains {
                if row.actor {
                    continue;
                }
                if row.retired
                    || (row.owner.is_scoped()
                        && staged
                            .record("profile_deletions", row.owner.id())
                            .is_some_and(|record| !record.is_deleted()))
                {
                    for (key, _) in staged.records(&row.domain) {
                        staged.set(&row.domain, &key, None, 0, device);
                    }
                    staged.mark_pending(&row.domain);
                    changed = true;
                    continue;
                }
                if let Some((key, raw)) = &row.snapshot {
                    if row.base == DOMAIN_LIBRARY {
                        migrate_library_keys(&mut staged, &row.domain)?;
                    }
                    nova_sync::prepare_snapshot(
                        &mut staged,
                        device,
                        &row.domain,
                        &row.baseline,
                        None,
                        true,
                        false,
                    )?;
                    // Whole-model snapshots queued before this projection is
                    // published must rebase on the model they were taken from.
                    if row.owner.id() == self.input.owner.id()
                        && matches!(key.as_str(), "library" | EPISODE_PROGRESS_KEY)
                    {
                        let storage_key = row.owner.key(key);
                        let previous = staged.extra_value(&storage_key)?;
                        model_marks.push((storage_key, previous));
                    }
                    staged.queue_extra(&row.owner.key(key), Some(raw.clone()));
                    if written.insert((
                        row.owner.id().to_owned(),
                        row.owner.is_scoped(),
                        key.clone(),
                    )) {
                        written_rows.push(row);
                    }
                    staged.mark_pending(&row.domain);
                    changed = true;
                }
            }
            if changed {
                nova_sync::publish(&mut live, staged, |staged| staged.save())?;
                for (storage_key, previous) in model_marks.drain(..) {
                    persistence::projection_committed(storage_key, previous);
                }
                for row in &written_rows {
                    let (key, _) = row.snapshot.as_ref().unwrap();
                    if let Some(semantic) = row.semantic.as_ref()
                        && let Some(refresh) =
                            unified_search::commit_snapshot_change(&row.owner, semantic)
                    {
                        refreshes.push(refresh);
                    }
                    snapshot_metadata_committed(&row.owner, key);
                }
            }
            Ok(())
        })();
        let owners: Vec<_> = expected
            .into_iter()
            .map(|(owner, _)| {
                let revision = owner.revision_token().read();
                (owner, revision.wrapping_add(revision % 2))
            })
            .collect();
        if let Err(error) = attempt {
            // Only our own failed clone/stage attempt advanced these counters;
            // WRITE_SERIAL remains held and no candidate was published. Keep
            // the exact payload/basis and validate the known attempt revisions
            // on retry; any intervening writer still supersedes this batch.
            *self.retry_owners.lock().unwrap() = Some(owners);
            drop(writes);
            return Err(error.to_string());
        }
        let revision = owners
            .iter()
            .find(|(owner, _)| owner.id() == self.input.owner.id())
            .map(|(_, revision)| *revision)
            .unwrap();
        let committed = ProjectionCommit {
            revision,
            clock: live.clock(),
            owners,
        };
        drop(writes);
        *self.committed.lock().unwrap() = Some(committed.clone());
        drop(live);
        drop(_serial);
        for refresh in refreshes {
            unified_search::post_snapshot_change(refresh);
        }
        Ok(Some(committed))
    }
}
impl persistence::OrderedOperation for ProjectionWork {
    fn save(&self) -> Result<(), String> {
        #[cfg(test)]
        self.attempts.fetch_add(1, Ordering::AcqRel);
        let result: Result<Arc<ProjectionReceipt>, String> = (|| {
            if !self.local_done.load(Ordering::Acquire) {
                if let Some(local) = &self.input.local
                    && !self
                        .input
                        .owner
                        .retired()
                        .map_err(|error| error.to_string())?
                {
                    local.save(&self.input.owner)?;
                }
                self.local_done.store(true, Ordering::Release);
            }
            let _applying = ApplyingGuard::new();
            let batch = self.prepare()?;
            #[cfg(test)]
            if let Some(hook) = self.before_commit.lock().unwrap().take() {
                self.input.owner.run(hook);
            }
            let Some(committed) = self.commit(&batch)? else {
                return Ok(Arc::new(ProjectionReceipt {
                    clock: batch.preparation_clock,
                    batch,
                    revision: 0,
                    owners: Vec::new(),
                    superseded: true,
                    plugins: Mutex::new(None),
                }));
            };
            let revision = committed.revision;
            let clock = committed.clock;
            let plugins = if batch
                .domains
                .iter()
                .any(|row| row.owner == self.input.owner && row.base == DOMAIN_PLUGIN_SETTINGS)
            {
                Some(plugin_settings::prepare_backend(self.input.owner.clone())?)
            } else {
                None
            };
            if batch
                .domains
                .iter()
                .any(|row| row.owner == self.input.owner && row.base == DOMAIN_LAST_STREAM)
            {
                self.input
                    .owner
                    .run(|| last_stream::prepare_activation(&self.last_stream_cache))
                    .map_err(|error| error.to_string())?;
            }
            Ok(Arc::new(ProjectionReceipt {
                batch,
                revision,
                clock,
                plugins: Mutex::new(plugins),
                owners: committed.owners,
                superseded: false,
            }))
        })();
        if result.is_ok() {
            (self.callback.lock().unwrap())(result.clone());
        }
        result.map(|_| ())
    }
    fn failed(&self, error: &str) {
        (self.callback.lock().unwrap())(Err(error.to_owned()));
    }
}
struct ProjectionPhase {
    operation: Arc<dyn persistence::OrderedOperation>,
    failure: Mutex<Box<dyn FnMut(String) + Send>>,
}
impl persistence::OrderedOperation for ProjectionPhase {
    fn save(&self) -> Result<(), String> {
        self.operation.save()
    }
    fn failed(&self, error: &str) {
        (self.failure.lock().unwrap())(error.to_owned());
    }
}

impl Bridge {
    fn start_sync_projection(&self) {
        let (generation, domains, replay_pending, scan_after, scan_remaining) = {
            let mut state = self.sync_projection.lock().unwrap();
            if state.closed
                || state.current.is_some()
                || (state.latest.is_empty() && !state.replay_pending)
            {
                return;
            }
            state.next += 1;
            let generation = state.next;
            state.current = Some(generation);
            state.error = None;
            (
                generation,
                std::mem::take(&mut state.latest)
                    .into_iter()
                    .collect::<Vec<_>>(),
                std::mem::take(&mut state.replay_pending),
                state.scan_after.clone(),
                state.scan_remaining,
            )
        };
        let source = profiles::active_context();
        let owner = profiles::ProfileStore::capture();
        let (
            addons,
            packages,
            preference_edits,
            preference_save_at,
            modal_identity,
            provider_packages,
            provider_metadata,
        ) = {
            let state = self.shared.lock().unwrap();
            (
                addon_mgr::AddonProjectionInput::capture(&state),
                addon_packages::PackageProjectionInput::capture(&state),
                state.playback_preference_edits.clone(),
                state.playback_preference_save_at,
                state
                    .modal_item
                    .as_ref()
                    .filter(|item| item.type_ != "movie")
                    .map(|item| (item.type_.clone(), item.id.clone())),
                state.loaded_packages.values().cloned().collect(),
                state
                    .installed
                    .iter()
                    .filter(|addon| addon.enabled && addon.available)
                    .map(|addon| nova_providers::MetadataAddon {
                        url: addon.url.clone(),
                        manifest: addon.manifest.clone(),
                    })
                    .collect(),
            )
        };
        let local_allowed = source
            .session
            .as_ref()
            .is_none_or(|session| session.authoritative_edits_allowed())
            && self.profile_loaded_epoch.load(Ordering::Acquire) == source.epoch
            && !profile_policy::entry_blocked();
        let local = local_allowed.then(|| profile_actions::OutgoingTransition::for_sync(self));
        let settings_revision = source
            .session
            .as_ref()
            .map(|session| session.settings_edits.lock().unwrap().revision())
            .unwrap_or_default();
        let mut domains = domains;
        if domains
            .iter()
            .any(|domain| domain == DOMAIN_LIBRARY || domain == &owner.domain(DOMAIN_LIBRARY))
        {
            let progress = owner.domain(DOMAIN_PROGRESS);
            if !domains.contains(&progress) {
                domains.push(progress);
            }
        }
        let input = ProjectionInput {
            generation,
            source,
            owner,
            domains,
            replay_pending,
            scan_after,
            scan_remaining,
            addons,
            packages,
            provider_packages,
            provider_metadata,
            settings_revision,
            catalog_generation: self.catalog_gen.load(Ordering::Acquire),
            local,
            preference_edits,
            preference_save_at,
            modal_identity,
        };
        let bridge = self.clone();
        #[cfg(test)]
        let mut receipt_hold = HOLD_PROJECTION_RECEIPT.with(|slot| slot.borrow_mut().take());
        let work = Arc::new_cyclic(|weak: &std::sync::Weak<ProjectionWork>| {
            let weak = weak.clone();
            ProjectionWork {
                input,
                #[cfg(test)]
                attempts: AtomicU64::new(0),
                #[cfg(test)]
                before_commit: Mutex::new(
                    BEFORE_SNAPSHOT_COMMIT.with(|slot| slot.borrow_mut().take()),
                ),
                prepared: Mutex::default(),
                committed: Mutex::default(),
                retry_owners: Mutex::default(),
                local_done: AtomicBool::new(false),
                local_acknowledged: AtomicBool::new(false),
                admission: AtomicU64::new(0),
                last_stream_cache: self.last_stream.clone(),
                callback: Mutex::new(Box::new(move |result| {
                    let Some(work) = weak.upgrade() else {
                        return;
                    };
                    let bridge = bridge.clone();
                    #[cfg(test)]
                    let successful = result.is_ok();
                    let deliver = move || bridge.sync_projection_prepared(work, result);
                    #[cfg(test)]
                    if successful && let Some(hold) = receipt_hold.take() {
                        *hold.lock().unwrap() = Some(Box::new(deliver));
                        return;
                    }
                    let _ = profiles::invoke_account(deliver);
                })),
            }
        });
        #[cfg(test)]
        {
            self.sync_projection.lock().unwrap().last_work = Some(Arc::downgrade(&work));
        }
        self.admit_sync_projection(work);
    }
    fn admit_sync_projection(&self, work: Arc<ProjectionWork>) {
        if self.sync_projection.lock().unwrap().closed {
            return;
        }
        if profiles::active_context() != work.input.source {
            if work.input.replay_pending {
                self.sync_projection.lock().unwrap().replay_pending = true;
            }
            self.finish_sync_projection(work.input.generation, work.input.domains.clone(), None);
            return;
        }
        let source = work.input.local.as_ref().map(|_| &work.input.source);
        match persistence::try_ordered_operation(work.clone(), source) {
            Ok(Some(sequence)) => {
                work.admission.store(sequence, Ordering::Release);
            }
            Ok(None) => {
                let bridge = self.clone();
                persistence::when_ordered_capacity(move || {
                    let _ = profiles::invoke_account(move || bridge.admit_sync_projection(work));
                });
            }
            Err(error) => {
                self.finish_sync_projection(work.input.generation, Vec::new(), Some(error))
            }
        }
    }
    fn sync_projection_prepared(
        &self,
        work: Arc<ProjectionWork>,
        result: Result<Arc<ProjectionReceipt>, String>,
    ) {
        if work.local_done.load(Ordering::Acquire)
            && !work.local_acknowledged.swap(true, Ordering::AcqRel)
        {
            profiles::with_context(work.input.source.clone(), || {
                if let Ok(mut state) = self.shared.lock()
                    && state.playback_preference_save_at == work.input.preference_save_at
                {
                    state
                        .playback_preference_edits
                        .retain(|key, value| work.input.preference_edits.get(key) != Some(value));
                    if state.playback_preference_edits.is_empty() {
                        state.playback_preference_save_at = None;
                    }
                }
            });
        }
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(error) => {
                let mut state = self.sync_projection.lock().unwrap();
                if state.current != Some(work.input.generation) || state.closed {
                    return;
                }
                state.error = Some(error.clone());
                io::record_write_failure(storage::Error::new(
                    storage::ErrorKind::Transaction,
                    error,
                ));
                #[cfg(test)]
                if state.waiting {
                    state.waiting = false;
                    slint::quit_event_loop().unwrap();
                }
                return;
            }
        };
        self.publish_sync_projection(work, receipt);
    }
    fn defer_sync_publication(&self, work: Arc<ProjectionWork>, receipt: Arc<ProjectionReceipt>) {
        let bridge = self.clone();
        // A non-UI phase waits for the contested owner boundary. It shares the
        // same retained writer, so shutdown joins it and no detached waiter can
        // survive a replacement operation.
        let callback = Mutex::new(Some(move || {
            let _ = profiles::invoke_account(move || bridge.publish_sync_projection(work, receipt));
        }));
        let operation: Arc<dyn persistence::OrderedOperation> = Arc::new(move || {
            let handle = nova_sync::local_store().map_err(|error| error.to_string())?;
            let store = handle.lock().unwrap();
            let serial = profiles::WRITE_SERIAL.lock().unwrap();
            drop(serial);
            drop(store);
            if let Some(callback) = callback.lock().unwrap().take() {
                callback();
            }
            Ok(())
        });
        self.admit_sync_phase(operation);
    }
    fn admit_sync_phase(&self, operation: Arc<dyn persistence::OrderedOperation>) {
        self.admit_sync_phase_owned(operation, None);
    }
    fn admit_sync_phase_owned(
        &self,
        operation: Arc<dyn persistence::OrderedOperation>,
        source: Option<profiles::Context>,
    ) {
        if self.sync_projection.lock().unwrap().closed {
            return;
        }
        let generation = self.sync_projection.lock().unwrap().current;
        let failure_bridge = self.clone();
        let observed: Arc<dyn persistence::OrderedOperation> = Arc::new(ProjectionPhase {
            operation: operation.clone(),
            failure: Mutex::new(Box::new(move |error| {
                let bridge = failure_bridge.clone();
                let _ = profiles::invoke_account(move || {
                    let mut state = bridge.sync_projection.lock().unwrap();
                    if state.current != generation || state.closed {
                        return;
                    }
                    state.error = Some(error.clone());
                    io::record_write_failure(storage::Error::new(
                        storage::ErrorKind::Transaction,
                        error,
                    ));
                    #[cfg(test)]
                    if state.waiting {
                        state.waiting = false;
                        slint::quit_event_loop().unwrap();
                    }
                });
            })),
        });
        match persistence::try_ordered_operation(observed, source.as_ref()) {
            Ok(Some(_)) => {}
            Ok(None) => {
                let bridge = self.clone();
                persistence::when_ordered_capacity(move || {
                    let _ = profiles::invoke_account(move || {
                        bridge.admit_sync_phase_owned(operation, source)
                    });
                });
            }
            Err(error) => {
                let current = self.sync_projection.lock().unwrap().current;
                if let Some(current) = current {
                    self.finish_sync_projection(current, Vec::new(), Some(error));
                }
            }
        }
    }
    fn publish_sync_projection(&self, work: Arc<ProjectionWork>, receipt: Arc<ProjectionReceipt>) {
        {
            let state = self.sync_projection.lock().unwrap();
            if state.closed || state.current != Some(work.input.generation) {
                return;
            }
        }
        if work.input.replay_pending {
            let mut state = self.sync_projection.lock().unwrap();
            state.scan_after = receipt.batch.scan_after.clone();
            state.scan_remaining =
                (receipt.batch.scan_remaining > 0).then_some(receipt.batch.scan_remaining);
            state.replay_pending |= receipt.batch.scan_remaining > 0;
        }
        if receipt.superseded {
            #[cfg(test)]
            before_projection_replacement();
            self.finish_sync_projection(
                work.input.generation,
                receipt
                    .batch
                    .domains
                    .iter()
                    .map(|row| row.domain.clone())
                    .chain(work.input.domains.iter().cloned())
                    .collect(),
                None,
            );
            return;
        }
        let handle = match nova_sync::local_store() {
            Ok(handle) => handle,
            Err(error) => {
                self.finish_sync_projection(
                    work.input.generation,
                    Vec::new(),
                    Some(error.to_string()),
                );
                return;
            }
        };
        let Ok(store) = handle.try_lock() else {
            self.defer_sync_publication(work, receipt);
            return;
        };
        let Ok(serial) = profiles::WRITE_SERIAL.try_lock() else {
            drop(store);
            self.defer_sync_publication(work, receipt);
            return;
        };
        let Ok(mut state) = self.shared.try_lock() else {
            drop(serial);
            drop(store);
            self.defer_sync_publication(work, receipt);
            return;
        };
        let current = profiles::active_context();
        let same_allocation = current == work.input.source;
        let Some(admission) = persistence::try_admission_revision() else {
            drop(state);
            drop(serial);
            drop(store);
            self.defer_sync_publication(work, receipt);
            return;
        };
        let bases_match = receipt
            .batch
            .domains
            .iter()
            .filter(|row| !row.actor && !row.retired)
            .all(|row| store.domain_digest(&row.domain).as_ref() == Some(&row.basis));
        if !bases_match || store.clock() != receipt.clock {
            drop(state);
            drop(serial);
            drop(store);
            #[cfg(test)]
            before_projection_replacement();
            self.finish_sync_projection(
                work.input.generation,
                receipt
                    .batch
                    .domains
                    .iter()
                    .map(|row| row.domain.clone())
                    .chain(work.input.domains.iter().cloned())
                    .collect(),
                None,
            );
            return;
        }
        let unchanged = bases_match
            && same_allocation
            && work.input.owner.revision_token().read() == receipt.revision
            && receipt.revision.is_multiple_of(2)
            && store.clock() == receipt.clock
            && work.admission.load(Ordering::Acquire) == admission
            && current.session.as_ref().is_none_or(|session| {
                session.settings_edits.lock().unwrap().revision() == work.input.settings_revision
            });
        let unchanged = unchanged
            && (state.playback_preference_edits.is_empty()
                || state.playback_preference_save_at == work.input.preference_save_at)
            && (!receipt.batch.addon_publication
                || (work.input.addons.matches(&state)
                    && work.input.packages.matches(&state)
                    && work.input.catalog_generation == self.catalog_gen.load(Ordering::Acquire)));
        let loaded = self.profile_loaded_epoch.load(Ordering::Acquire) == current.epoch
            && !profile_policy::entry_blocked()
            && current
                .session
                .as_ref()
                .is_none_or(|session| session.authoritative_edits_allowed());
        if !unchanged && same_allocation && loaded {
            drop(state);
            drop(serial);
            drop(store);
            #[cfg(test)]
            before_projection_replacement();
            self.finish_sync_projection(
                work.input.generation,
                receipt
                    .batch
                    .domains
                    .iter()
                    .map(|row| row.domain.clone())
                    .chain(work.input.domains.iter().cloned())
                    .collect(),
                None,
            );
            return;
        }
        if !same_allocation
            && receipt
                .batch
                .domains
                .iter()
                .any(|row| row.owner.id() == current.id)
        {
            // A→B→A requires a new capture/preparation for new A. Never retarget
            // this old allocation's inventory, settings or typed model DTO.
            drop(state);
            drop(serial);
            drop(store);
            self.finish_sync_projection(
                work.input.generation,
                receipt
                    .batch
                    .domains
                    .iter()
                    .map(|row| row.domain.clone())
                    .chain(work.input.domains.iter().cloned())
                    .collect(),
                None,
            );
            return;
        }
        let publish = same_allocation && loaded && unchanged;
        let mut live = if publish {
            receipt
                .batch
                .live
                .lock()
                .unwrap()
                .take()
                .unwrap_or_default()
        } else {
            LiveProjectionData::default()
        };
        let old_settings = state.cache_settings.clone();
        if let Some(entries) = live.entries.take() {
            state.entries = entries;
        }
        if let Some(progress) = live.progress.take() {
            state.progress = progress;
        }
        if publish {
            // Still under the writer serialization: later local snapshots are
            // taken from these models and need no rebase.
            persistence::projection_published(&work.input.owner.key("library"));
            persistence::projection_published(&work.input.owner.key(EPISODE_PROGRESS_KEY));
        }
        if let Some(settings) = &live.settings {
            state.cache_settings = settings.clone();
        }
        if let Some(hidden) = live.continue_hidden.take() {
            state.continue_hidden = hidden;
        }
        if let Some(addons) = &mut live.addons {
            addons.publish_state(&mut state);
        }
        if let Some(packages) = live.packages.take() {
            state.package_descriptors = packages;
        }
        let policy_changed = receipt.batch.policy_invalid
            || if let Some(policy) = live.policy.as_ref() {
                if let Some(session) = current.session.as_ref() {
                    let mut applied = session.applied_policy.lock().unwrap();
                    let changed = *applied != *policy;
                    *applied = policy.clone();
                    changed
                } else {
                    true
                }
            } else {
                false
            };
        drop(state);
        drop(serial);
        drop(store);
        let _applying = ApplyingGuard::new();
        // Gate before any model rebuild can enter ordinary synchronous policy enforcement.
        let policy_stop = if publish && policy_changed {
            self.profile_policy_changed_after_projection()
        } else {
            None
        };
        for error in &receipt.batch.errors {
            storage::report(storage::Error::new(storage::ErrorKind::Schema, error));
        }
        if publish && !receipt.batch.domains.is_empty() {
            if let Some(settings) = live.settings.take() {
                self.install_applied_settings(&settings);
                set_active_cache_settings(settings.clone());
                self.settings_to_ui();
                if old_settings.include_specials_in_progress
                    != settings.include_specials_in_progress
                    || old_settings.title_progress != settings.title_progress
                {
                    self.refresh_progress_scope_ui();
                    self.apply_episode_rows();
                    self.apply_season_cards();
                    self.request_progress_projection();
                    release_reminders::cancel_profile_notifications(work.input.owner.id());
                }
                if old_settings.spoiler_protection != settings.spoiler_protection
                    || old_settings.show_unwatched_thumbs != settings.show_unwatched_thumbs
                {
                    if settings.spoiler_protection {
                        release_reminders::cancel_profile_notifications(work.input.owner.id());
                    }
                    self.refresh_spoiler_presentation();
                }
            }
            if let Some(addons) = live.addons.take() {
                self.finish_synced_addons(addons, false);
            }
            if let Some(plugins) = receipt.plugins.lock().unwrap().take() {
                nova_providers::plugin_settings::activate_plugin_settings(plugins);
                if let Some(app) = self.app().filter(|app| app.get_addon_config_open()) {
                    self.refresh_plugin_settings_ui(&app.get_addon_config_url());
                }
            }
            self.sync_projection_effects(&work.input, &receipt.batch);
        }
        if let Some(rows) = &receipt.batch.directory {
            // Device-owned presentation preference is read from current RAM,
            // independently of the captured personal allocation; no KV read.
            self.publish_prepared_profiles(
                rows,
                profiles::device_preferences().open_last_profile_on_startup,
            );
        }
        if receipt
            .batch
            .domains
            .iter()
            .any(|row| row.base == nova_sync::DOMAIN_PEERS)
        {
            self.sync_status_to_ui();
            if let Some(engine) = nova_sync::engine() {
                if let Some(name) = engine.take_removed_notice() {
                    let name = if name.trim().is_empty() {
                        None
                    } else {
                        Some(name)
                    };
                    self.set_sync_notice(SyncNotice::RemovedFromSync(name));
                }
                engine.sync_now();
            }
        }
        if let Some(capture) = policy_stop {
            self.persist_policy_stop_then_ack(work, receipt, capture);
        } else {
            self.ack_sync_projection(work, receipt);
        }
    }
    fn persist_policy_stop_then_ack(
        &self,
        work: Arc<ProjectionWork>,
        receipt: Arc<ProjectionReceipt>,
        capture: playback::PolicyStopCapture,
    ) {
        let source = work.input.source.clone();
        let owner = work.input.owner.clone();
        let capture = Arc::new(capture);
        let bridge = self.clone();
        let completion = Mutex::new(Some((
            bridge,
            work,
            receipt,
            capture.clone(),
            source.clone(),
        )));
        let operation: Arc<dyn persistence::OrderedOperation> = Arc::new(move || {
            if !owner.retired().map_err(|error| error.to_string())? {
                capture.transition.save(&owner)?;
            }
            if let Some((bridge, work, receipt, capture, source)) =
                completion.lock().unwrap().take()
            {
                let progress = owner.domain(DOMAIN_PROGRESS);
                let _ = profiles::invoke_account(move || {
                    if profiles::is_current(&source) {
                        bridge.complete_policy_stop(&capture);
                    }
                    bridge.sync_apply(vec![progress]);
                    bridge.ack_sync_projection(work, receipt);
                });
            }
            Ok(())
        });
        self.admit_sync_phase_owned(operation, Some(source));
    }

    fn ack_sync_projection(&self, work: Arc<ProjectionWork>, receipt: Arc<ProjectionReceipt>) {
        let bridge = self.clone();
        let completion = Mutex::new(Some(bridge));
        let operation: Arc<dyn persistence::OrderedOperation> = Arc::new(move || {
            let _applying = ApplyingGuard::new();
            let handle = nova_sync::local_store().map_err(|error| error.to_string())?;
            let mut retry = Vec::new();
            for row in &receipt.batch.domains {
                if row.actor {
                    continue;
                }
                row.owner.run(|| -> Result<(), String> {
                    let mut live = handle.lock().unwrap();
                    let _serial = profiles::WRITE_SERIAL.lock().unwrap();
                    // A later authoritative raw write can invalidate this
                    // materialization even if the record digest did not change.
                    if receipt
                        .owners
                        .iter()
                        .find(|(owner, _)| owner.id() == row.owner.id())
                        .is_some_and(|(_, revision)| row.owner.revision_token().read() != *revision)
                    {
                        retry.push(row.domain.clone());
                        return Ok(());
                    }
                    if !row.retired && live.domain_digest(&row.domain).as_ref() != Some(&row.basis)
                    {
                        retry.push(row.domain.clone());
                        return Ok(());
                    }
                    let basis = if row.retired {
                        live.domain_digest(&row.domain).unwrap_or_default()
                    } else {
                        row.basis.clone()
                    };
                    nova_sync::stage_with(
                        &mut live,
                        |staged| {
                            staged
                                .mark_projected(&row.domain, &basis)
                                .map_err(|error| error.to_string())
                        },
                        |_| Ok(()),
                    )?;
                    if row.base == DOMAIN_VIEWING_ACTIVITY
                        && live.domain_digest(&row.domain).as_ref() == Some(&row.basis)
                    {
                        io::projection_acknowledged(VIEWING_ACTIVITY_KEY, row.activity_guard);
                    }
                    Ok(())
                })?;
            }
            if retry.is_empty() {
                work.input
                    .owner
                    .run(|| addon_mgr::cleanup_synced_addons(&receipt.batch.cleanup));
                if receipt.batch.domains.iter().any(|row| {
                    row.owner == work.input.owner
                        && matches!(row.base.as_str(), DOMAIN_PACKAGES | DOMAIN_ADDONS)
                }) && let Err(error) =
                    addon_packages::remember_owned_projection(&work.input.owner)
                {
                    io::record_write_failure(storage::Error::new(
                        storage::ErrorKind::Transaction,
                        error,
                    ));
                }
            }
            if let Some(bridge) = completion.lock().unwrap().take() {
                let generation = work.input.generation;
                let _ = profiles::invoke_account(move || {
                    bridge.finish_sync_projection(generation, retry, None)
                });
            }
            Ok(())
        });
        self.admit_sync_phase(operation);
    }
    fn finish_sync_projection(&self, generation: u64, retry: Vec<String>, error: Option<String>) {
        let waiting = {
            let mut state = self.sync_projection.lock().unwrap();
            if state.current != Some(generation) {
                return;
            }
            state.current = None;
            state.error = error.clone();
            #[cfg(test)]
            if !retry.is_empty() {
                state.retried += 1;
            }
            if !state.closed {
                for domain in retry {
                    if state.latest.len() < 64 {
                        state.latest.insert(domain);
                    }
                }
            }
            #[cfg(test)]
            {
                state.waiting && state.latest.is_empty() && !state.replay_pending
            }
            #[cfg(not(test))]
            {
                false
            }
        };
        if let Some(error) = error {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
        self.start_sync_projection();
        if waiting {
            slint::quit_event_loop().unwrap();
        }
    }
    fn sync_projection_effects(&self, input: &ProjectionInput, batch: &PreparedProjectionBatch) {
        let active: BTreeSet<_> = batch
            .domains
            .iter()
            .filter(|row| row.owner == input.owner)
            .map(|row| row.base.as_str())
            .collect();
        let pages = active.contains(DOMAIN_LIBRARY)
            || active.contains(DOMAIN_PROGRESS)
            || active.contains(DOMAIN_CONTINUE_HIDDEN);
        // Behind a playing video these rebuilds (every library title's
        // episode cache read and parsed, all Home rows replaced) stalled the
        // thread that draws it; they run once the pages show again.
        if pages && !self.hold_page_refresh(active.contains(DOMAIN_LIBRARY)) {
            if active.contains(DOMAIN_LIBRARY) {
                self.refresh_library_facts();
            }
            self.apply_episode_rows();
            self.refresh_pages_in_background();
        }
        for base in active {
            match base {
                // Deliver in the background; rebuild the reminder panel (a
                // full library parse) only while the Calendar shows it.
                release_reminders::DOMAIN => self.reconcile_release_reminders_periodic(),
                watch_queue::ITEMS | watch_queue::ORDER | watch_queue::CURSOR => {
                    self.shared.lock().unwrap().watch_queue.entries = None;
                    self.refresh_watch_queue();
                }
                activity_sync::BOOKMARKS => {
                    self.refresh_bookmarks();
                    self.reload_scene_bookmarks();
                }
                activity_sync::STATS => self.reload_synced_viewing_journal(),
                stremio::DOMAIN => self.stremio_wake(),
                list_services::DOMAIN => self.list_services_wake(),
                nova_tracking::peer::TRACKING_DOMAIN => self.tracking_sync_apply(),
                nova_tracking::TRACKING_COMPLETION_DOMAIN => self.tracking_completion_sync_apply(),
                smart_offline::DOMAIN => {
                    smart_offline::trigger();
                    self.refresh_smart_offline_if_shown();
                }
                last_stream::FAMILY_DOMAIN => self.last_stream.invalidate_owner(input.owner.id()),
                DOMAIN_LAST_STREAM
                    if self.app().is_some_and(|app| app.get_stream_selector_open()) =>
                {
                    self.apply_stream_filter();
                }
                _ => {}
            }
        }
        addon_packages::reconcile_after_projection(self);
    }
    pub(super) fn close_sync_projections(&self) {
        let mut state = self.sync_projection.lock().unwrap();
        state.closed = true;
        state.latest.clear();
        state.replay_pending = false;
        // Admitted phases remain owned and drained/joined by persistence::Worker.
        // No UI ACK is fabricated after event-loop shutdown; pending is durable.
        state.current = None;
    }
    #[cfg(test)]
    pub(super) fn sync_apply_and_wait(&self, domains: Vec<String>) {
        self.sync_apply(domains);
        self.wait_sync_projection();
    }
    #[cfg(test)]
    pub(super) fn wait_sync_projection(&self) {
        {
            let mut state = self.sync_projection.lock().unwrap();
            if state.current.is_none() || state.error.is_some() {
                return;
            }
            state.waiting = true;
        }
        // A quit meant for an earlier wait can end this loop early.
        let started = std::time::Instant::now();
        loop {
            slint::run_event_loop().unwrap();
            let mut state = self.sync_projection.lock().unwrap();
            if state.current.is_none() || state.error.is_some() {
                state.waiting = false;
                break;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(30),
                "the sync batch never finished"
            );
            // The quit that ended this pass may have used the request up.
            state.waiting = true;
        }
        self.wait_progress_projection();
    }
    /// The Library and Home views a sync batch asked for come from a worker.
    #[cfg(test)]
    pub(super) fn wait_progress_projection(&self) {
        if !self.progress_projection_running() {
            return;
        }
        // Not a timer: some fixtures mock the clock.
        let bridge = self.clone();
        let done = Arc::new(AtomicBool::new(false));
        let watched = done.clone();
        thread::spawn(move || {
            let started = std::time::Instant::now();
            while bridge.progress_projection_running()
                && started.elapsed() < std::time::Duration::from_secs(10)
            {
                thread::sleep(std::time::Duration::from_millis(3));
            }
            watched.store(true, Ordering::Release);
            slint::quit_event_loop().unwrap();
        });
        while !done.load(Ordering::Acquire) {
            slint::run_event_loop().unwrap();
        }
        assert!(
            !self.progress_projection_running(),
            "the synced view was never shown"
        );
    }
}

#[cfg(test)]
mod tests {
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
                    serde_json::from_str(&owner.read(EPISODE_PROGRESS_KEY).unwrap().unwrap())
                        .unwrap();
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
                    let raw =
                        serde_json::to_string(&profile_policy::ProfilePolicy::default()).unwrap();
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
                        &serde_json::to_string(&HashMap::from([("episode", first.clone())]))
                            .unwrap(),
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
                            projected_activity(&[("series".into(), "{new invalid".into())])
                                .is_err()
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
                    serde_json::from_str(&nova_storage::try_get_str(&key).unwrap().unwrap())
                        .unwrap();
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
                    serde_json::from_str(&storage::try_get_str("addons").unwrap().unwrap())
                        .unwrap();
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
                                !error.contains("http://[")
                                    && !error.contains("credential-payload")
                            );
                        } else {
                            bridge.sync_apply_and_wait(vec![domain.clone()]);
                            let error = nova_storage::last_error().unwrap().message;
                            assert!(error.contains("addons") && error.contains("key fingerprint"));
                            assert!(
                                !error.contains("http://[")
                                    && !error.contains("credential-payload")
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
        nova_sync::prepare_snapshot(&mut store, 1, &domain, &rows[1..], None, false, false)
            .unwrap();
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
        let raw = serde_json::json!({"id":opaque_id,"type_":"series","name":"Unrelated show"})
            .to_string();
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
                .args(["--exact", "app::sync::tests::inactive_profiles_materialize_without_changing_local_selection", "--nocapture"])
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
                .args(["--exact", "app::sync::tests::synced_episode_aliases_agree_on_completion_and_explicit_unwatch", "--nocapture"])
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
        for (episode, position, watched, dev) in
            [(native, 1150.0, false, 1), (canonical, 0.0, true, 2)]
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
            episode_progress_alias_groups(&[
                video("a", None, revision),
                video("b", None, revision)
            ])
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
        let merged =
            merge_settings_fields(&local, &[("auto_retry_streams".into(), "false".into())]);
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
            serde_json::from_str(&records.iter().find(|(key, _)| key == "cache").unwrap().1)
                .unwrap();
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
}

#[cfg(test)]
mod addon_capability_sync_tests {
    use super::{SyncedAddon, merged_addon_capabilities};
    use nova_providers::ProviderCapabilities;
    #[test]
    fn older_peer_omission_preserves_local_choices_but_explicit_defaults_reset() {
        let old: SyncedAddon =
            serde_json::from_str(r#"{"enabled":true,"label":"AniKoto"}"#).unwrap();
        let streams_only = ProviderCapabilities {
            streams: true,
            metadata: false,
        };
        assert_eq!(
            merged_addon_capabilities(old.capabilities, Some(streams_only)),
            streams_only
        );
        assert_eq!(
            merged_addon_capabilities(old.capabilities, None),
            ProviderCapabilities::default()
        );
        let explicit: SyncedAddon = serde_json::from_str(
            r#"{"enabled":true,"capabilities":{"streams":true,"metadata":true}}"#,
        )
        .unwrap();
        assert_eq!(
            merged_addon_capabilities(explicit.capabilities, Some(streams_only)),
            ProviderCapabilities::default()
        );
    }
}
