//! Addons as records: capabilities, order and packages.
use super::*;

/// Wire format for one synced addon entry. `label` travels so every device
/// shows the same name (empty from older peers, then derived locally).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct SyncedAddon {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) capabilities: Option<nova_providers::ProviderCapabilities>,
    #[serde(default)]
    pub(super) label: String,
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) configure_ok: Option<bool>,
}

#[cfg(test)]
pub(super) fn merged_addon_capabilities(
    incoming: Option<nova_providers::ProviderCapabilities>,
    local: Option<nova_providers::ProviderCapabilities>,
) -> nova_providers::ProviderCapabilities {
    incoming.or(local).unwrap_or_default()
}

pub(super) fn addon_records(
    addons: &[AddonStore],
) -> Result<Vec<(String, String, u64)>, serde_json::Error> {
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
pub(in crate::app) fn persist_package_state(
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

impl Bridge {
    pub(super) fn sync_apply_addons(&self) -> nova_sync::Result<()> {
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
}
