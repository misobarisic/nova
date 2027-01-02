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

mod addon_records;
mod controls;
mod engine;
mod materialize;
mod migrations;
mod profile_projection;
mod projection;
mod setting_records;
mod snapshot;

pub(super) use addon_records::persist_package_state;
use addon_records::*;
pub(crate) use addon_records::{
    ADDON_ORDER_KEY, merge_addon_order_records, notify_addons, sort_by_synced_order,
};
#[cfg(test)]
pub(crate) use addon_records::{addon_order_record, merge_addon_order, sort_by_order};
pub(crate) use controls::ensure_device_name;
#[cfg(test)]
use controls::*;
#[cfg(test)]
pub(crate) use controls::{
    SYNC_INTERVAL_PRESETS, format_ago, sync_interval_index, sync_interval_preset,
};
#[cfg(any(test, all(target_os = "android", not(feature = "desktop"))))]
pub(super) use engine::retire_sync_request;
#[cfg(test)]
use engine::*;
pub(crate) use materialize::backfill_added_at;
pub(super) use materialize::episode_progress_alias_groups;
pub(super) use migrations::migrate_legacy_profiles;
use migrations::*;
#[cfg(target_os = "android")]
pub(super) use profile_projection::project_headless_profile;
use profile_projection::*;
pub(super) use profile_projection::{
    prepare_activation_aliases, prepare_activation_storage, prepare_playback_defaults,
    resolve_progress_alias_groups, validate_synced_addon_url,
};
pub(super) use projection::ProjectionCoordinator;
#[cfg(test)]
use projection::*;
use setting_records::*;
pub(super) use setting_records::{
    account_setting_records, persist_settings_patch, setting_can_override, shared_setting_value,
};
pub(crate) use setting_records::{notify_setting_choice, notify_settings};
use snapshot::*;
pub(crate) use snapshot::{SnapshotDomainRecords, persist_sync_snapshot, snapshot_domains};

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

impl Bridge {}

/// Start the sync engine (startup or Settings toggle-on). No-op when already
/// running.
impl Bridge {}

impl Bridge {}

fn activity_records(
    activity: &HashMap<String, ViewingActivity>,
) -> Result<Vec<(String, String, u64)>, serde_json::Error> {
    activity
        .iter()
        .map(|(id, value)| Ok((id.clone(), serde_json::to_string(value)?, 0)))
        .collect()
}

impl Bridge {}

#[cfg(test)]
mod tests;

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
