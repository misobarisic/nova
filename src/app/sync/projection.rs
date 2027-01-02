//! Applying remote records in the background, in order, and publishing them
//! on the UI thread.
use super::*;

#[cfg(test)]
pub(super) type HeldProjectionReceipt = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_PROJECTION_REPLACEMENT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static HOLD_PROJECTION_RECEIPT: std::cell::RefCell<Option<HeldProjectionReceipt>> = const { std::cell::RefCell::new(None) };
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
pub(in crate::app) struct ProjectionCoordinator {
    pub(super) next: u64,
    pub(super) current: Option<u64>,
    pub(super) latest: BTreeSet<String>,
    pub(super) replay_pending: bool,
    scan_after: Option<String>,
    scan_remaining: Option<usize>,
    pub(super) closed: bool,
    pub(super) error: Option<String>,
    #[cfg(test)]
    pub(super) waiting: bool,
    /// Batches prepared again because something else was saving meanwhile.
    #[cfg(test)]
    pub(super) retried: u64,
    #[cfg(test)]
    pub(super) last_work: Option<std::sync::Weak<ProjectionWork>>,
}

pub(super) type ProjectionBasis = BTreeMap<String, nova_sync::Version>;

pub(super) struct ProjectionInput {
    pub(super) generation: u64,
    pub(super) source: profiles::Context,
    pub(super) owner: profiles::ProfileStore,
    pub(super) domains: Vec<String>,
    pub(super) replay_pending: bool,
    scan_after: Option<String>,
    scan_remaining: Option<usize>,
    pub(super) addons: addon_mgr::AddonProjectionInput,
    pub(super) packages: addon_packages::PackageProjectionInput,
    provider_packages: Vec<Arc<nova_providers::AddonPackage>>,
    provider_metadata: Vec<nova_providers::MetadataAddon>,
    pub(super) settings_revision: u64,
    pub(super) catalog_generation: u64,
    pub(super) local: Option<profile_actions::OutgoingTransition>,
    preference_edits: HashMap<String, Option<PreferenceValue>>,
    preference_save_at: Option<std::time::Instant>,
    modal_identity: Option<(String, String)>,
}

pub(super) struct CapturedDomain {
    pub(super) owner: profiles::ProfileStore,
    pub(super) domain: String,
    pub(super) base: String,
    pub(super) basis: ProjectionBasis,
    pub(super) baseline: Vec<(String, String, u64)>,
    pub(super) snapshot: Option<(String, String)>,
    pub(super) activity_guard: Option<u64>,
    pub(super) actor: bool,
    pub(super) semantic: Option<unified_search::PreparedSnapshotChange>,
    pub(super) retired: bool,
}

#[derive(Default)]
pub(super) struct LiveProjectionData {
    pub(super) entries: Option<Vec<LibraryEntry>>,
    pub(super) progress: Option<HashMap<String, EpisodeProgress>>,
    pub(super) settings: Option<CacheSettings>,
    pub(super) continue_hidden: Option<HashMap<String, u64>>,
    pub(super) addons: Option<addon_mgr::PreparedAddonInventory>,
    pub(super) packages: Option<BTreeMap<String, addon_packages::PackageDescriptor>>,
    pub(super) policy: Option<profile_policy::ProfilePolicy>,
}

pub(super) struct PreparedProjectionBatch {
    pub(super) domains: Vec<CapturedDomain>,
    pub(super) live: Mutex<Option<LiveProjectionData>>,
    pub(super) errors: Vec<String>,
    pub(super) cleanup: Vec<String>,
    preparation_clock: nova_sync::Hlc,
    addon_publication: bool,
    policy_invalid: bool,
    pub(super) directory: Option<Vec<profiles::Profile>>,
    scan_after: Option<String>,
    scan_remaining: usize,
    pub(super) owners: Vec<(profiles::ProfileStore, u64, u64)>,
}

pub(super) struct ProjectionReceipt {
    pub(super) batch: Arc<PreparedProjectionBatch>,
    pub(super) revision: u64,
    pub(super) clock: nova_sync::Hlc,
    pub(super) plugins: Mutex<Option<nova_providers::plugin_settings::PreparedPluginSettings>>,
    pub(super) owners: Vec<(profiles::ProfileStore, u64)>,
    pub(super) superseded: bool,
}

#[derive(Clone)]
pub(super) struct ProjectionCommit {
    pub(super) revision: u64,
    pub(super) clock: nova_sync::Hlc,
    pub(super) owners: Vec<(profiles::ProfileStore, u64)>,
}

pub(super) type ProjectionCallback = Box<dyn FnMut(Result<Arc<ProjectionReceipt>, String>) + Send>;

pub(super) struct ProjectionWork {
    pub(super) input: ProjectionInput,
    pub(super) prepared: Mutex<Option<Arc<PreparedProjectionBatch>>>,
    pub(super) committed: Mutex<Option<ProjectionCommit>>,
    retry_owners: Mutex<Option<Vec<(profiles::ProfileStore, u64)>>>,
    local_done: AtomicBool,
    local_acknowledged: AtomicBool,
    pub(super) admission: AtomicU64,
    last_stream_cache: Arc<last_stream::Cache>,
    pub(super) callback: Mutex<ProjectionCallback>,
    #[cfg(test)]
    pub(super) before_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    pub(super) attempts: AtomicU64,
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
pub(super) static PROJECTION_STORE_CLONES: AtomicU64 = AtomicU64::new(0);

impl ProjectionWork {
    pub(super) fn prepare(&self) -> Result<Arc<PreparedProjectionBatch>, String> {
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
    pub(super) fn commit(
        &self,
        batch: &PreparedProjectionBatch,
    ) -> Result<Option<ProjectionCommit>, String> {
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

pub(super) struct ProjectionPhase {
    pub(super) operation: Arc<dyn persistence::OrderedOperation>,
    pub(super) failure: Mutex<Box<dyn FnMut(String) + Send>>,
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
    pub(super) fn start_sync_projection(&self) {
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
    pub(in crate::app) fn close_sync_projections(&self) {
        let mut state = self.sync_projection.lock().unwrap();
        state.closed = true;
        state.latest.clear();
        state.replay_pending = false;
        // Admitted phases remain owned and drained/joined by persistence::Worker.
        // No UI ACK is fabricated after event-loop shutdown; pending is durable.
        state.current = None;
    }
    #[cfg(test)]
    pub(in crate::app) fn sync_apply_and_wait(&self, domains: Vec<String>) {
        self.sync_apply(domains);
        self.wait_sync_projection();
    }
    #[cfg(test)]
    pub(in crate::app) fn wait_sync_projection(&self) {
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
    pub(in crate::app) fn wait_progress_projection(&self) {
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
