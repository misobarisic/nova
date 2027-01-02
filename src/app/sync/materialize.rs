//! Materialize: records become the app's own collections again.
use super::*;

impl Bridge {
    /// Push all current local state into the sync store. Called once at
    /// startup/after enabling; a no-op for records that already match.
    pub(in crate::app) fn sync_seed(&self) {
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
    pub(in crate::app) fn seed_playback_default_settings(&self) {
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
    pub(in crate::app) fn restore_playback_preferences_schema(&self) {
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

    pub(in crate::app) fn replay_sync_projection(&self) {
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
    pub(in crate::app) fn restore_sync_projection(&self) {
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
    pub(in crate::app) fn sync_apply(&self, domains: Vec<String>) {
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
    pub(in crate::app) fn sync_apply_synchronously(&self, domains: Vec<String>) {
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
    pub(in crate::app) fn refresh_remote_artwork_if_revision_changed(
        &self,
        previous_revision: u64,
    ) {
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
    pub(in crate::app) fn sync_reconcile_progress_aliases(&self) -> bool {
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
}

/// Only fresh, one-to-one metadata proof may join histories. Caption/number
/// matches and stale or multiply claimed aliases are deliberately ignored.
pub(in crate::app) fn episode_progress_alias_groups(
    videos: &[Video],
) -> Vec<(String, Vec<String>)> {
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
