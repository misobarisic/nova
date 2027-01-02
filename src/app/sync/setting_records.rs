//! Settings as records: which fields sync, and merging them back.
use super::*;

/// Rebase actual local field edits while the owner and serialized writer are
/// held. Reading before this boundary would allow another committed projection
/// to be overwritten between the read and the snapshot commit.
pub(in crate::app) fn persist_settings_patch<
    T: Serialize + serde::de::DeserializeOwned + Default,
>(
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

pub(super) const RECOMMENDATION_HIDDEN_PREFIX: &str = "home_recommendation_hidden:";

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
pub(in crate::app) fn settings_group_of(field: &str) -> Option<&'static str> {
    SYNCED_SETTINGS_GROUPS
        .iter()
        .find(|(_, fields)| fields.contains(&field))
        .map(|(key, _)| *key)
}

/// The field names carried by the group record key `record`, if it is one.
pub(in crate::app) fn settings_group_fields(record: &str) -> Option<&'static [&'static str]> {
    SYNCED_SETTINGS_GROUPS
        .iter()
        .find(|(key, _)| *key == record)
        .map(|(_, fields)| *fields)
}

/// Decompose settings into `(record key, json, 0)` records: one per ungrouped
/// top-level field, plus one object-valued record per group. Serializing the
/// struct generically means new fields sync without any wiring.
pub(super) fn settings_fields(settings: &CacheSettings) -> Vec<(String, String, u64)> {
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
pub(super) fn preserve_settings_snapshot(old: Option<&str>, raw: &str) -> String {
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
pub(in crate::app) fn setting_can_override(field: &str) -> bool {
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

pub(in crate::app) fn shared_setting_value(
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

pub(in crate::app) fn account_setting_records() -> Vec<(String, String)> {
    projection_store()
        .map(|engine| engine.records(DOMAIN_SETTINGS))
        .unwrap_or_default()
}

pub(super) fn live_settings_fields(settings: &CacheSettings) -> Vec<(String, String, u64)> {
    let records = account_setting_records();
    settings_fields_for_records(settings, &records)
}

pub(super) fn settings_fields_for_records(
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
pub(super) fn merge_category_order(
    categories: &mut Vec<String>,
    members: impl IntoIterator<Item = String>,
) {
    let members: BTreeSet<String> = members.into_iter().collect();
    categories.retain(|name| members.contains(name));
    let retained: BTreeSet<String> = categories.iter().cloned().collect();
    categories.extend(members.into_iter().filter(|name| !retained.contains(name)));
}

pub(super) fn merge_settings_fields(
    base: &CacheSettings,
    fields: &[(String, String)],
) -> CacheSettings {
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

impl Bridge {
    pub(super) fn sync_apply_settings(&self, publish_models: bool) -> nova_sync::Result<()> {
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
