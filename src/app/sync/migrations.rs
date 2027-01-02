//! Upgrades of records written by older versions.
use super::*;

/// Preserve legacy record clocks and snapshots in one transaction. In particular
/// progress action registers must not be restamped as a fresh watch action.
pub(in crate::app) fn migrate_legacy_profiles() -> nova_sync::Result<()> {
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
pub(super) fn migrate_library_removals(
    store: &mut nova_sync::Store,
    domain: &str,
) -> nova_sync::Result<()> {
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
pub(super) fn migrate_library_keys(
    store: &mut nova_sync::Store,
    domain: &str,
) -> nova_sync::Result<()> {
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
