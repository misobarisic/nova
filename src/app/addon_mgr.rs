//! Addon install / remove / refresh and the addon picker rows.
use super::*;

pub(super) fn revoke_provider_authority(url: &str) {
    nova_providers::plugin_settings::revoke_provider(
        &profiles::ProfileStore::capture().domain("plugin_settings"),
        url,
    );
}
static ADDON_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The desired inventory is prepared without touching UI, provider authority,
/// package workers or storage. Only the owning sync transaction may publish it.
pub(super) struct PreparedAddonInventory {
    pub snapshot: Vec<AddonStore>,
    installed: Vec<Installed>,
    removed: Vec<String>,
    disabled: Vec<String>,
    chosen_url: Option<String>,
    labels_changed: bool,
}

impl PreparedAddonInventory {
    pub(super) fn publish_state(&mut self, state: &mut Shared) {
        for entry in &mut self.installed {
            if entry.generation == 0 {
                entry.generation = ADDON_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
        }
        state.installed = std::mem::take(&mut self.installed);
        let members: HashSet<_> = state
            .installed
            .iter()
            .map(|addon| addon.url.clone())
            .collect();
        state.refreshing.retain(|url| members.contains(url));
        state.chosen_addon = self
            .chosen_url
            .as_ref()
            .and_then(|url| {
                state
                    .installed
                    .iter()
                    .position(|addon| &addon.url == url && addon.enabled)
            })
            .unwrap_or(usize::MAX);
    }
    pub(super) fn removed_urls(&self) -> Vec<String> {
        self.removed.clone()
    }
}

pub(super) fn cleanup_synced_addons(urls: &[String]) {
    for url in urls {
        delete_cached_manifest_for(url);
    }
}

/// UI-owned allocation data captured before handing preparation to the writer.
#[derive(Clone)]
pub(super) struct AddonProjectionInput {
    previous: Vec<Installed>,
    chosen_url: Option<String>,
}
impl AddonProjectionInput {
    pub(super) fn capture(state: &Shared) -> Self {
        Self {
            previous: state.installed.clone(),
            chosen_url: state
                .installed
                .get(state.chosen_addon)
                .map(|addon| addon.url.clone()),
        }
    }
    pub(super) fn matches(&self, state: &Shared) -> bool {
        self.previous.len() == state.installed.len()
            && self
                .previous
                .iter()
                .zip(&state.installed)
                .all(|(old, current)| {
                    old.url == current.url
                        && old.label == current.label
                        && old.enabled == current.enabled
                        && old.configure_ok == current.configure_ok
                        && old.available == current.available
                        && old.generation == current.generation
                        && old.manifest.id == current.manifest.id
                        && old.manifest.version == current.manifest.version
                })
    }
    pub(super) fn prepare(
        &self,
        desired: Vec<AddonStore>,
        order: Option<Vec<String>>,
        persisted: Vec<AddonStore>,
    ) -> nova_sync::Result<PreparedAddonInventory> {
        let previous = &self.previous;
        let chosen_url = self.chosen_url.clone();
        let mut installed = Vec::with_capacity(desired.len());
        let mut snapshot = Vec::with_capacity(desired.len());
        for addon in desired {
            // Do not include the URL in errors: configured URLs can carry
            // credentials. Invalid identities remain in the record store.
            sync::validate_synced_addon_url(&addon.url)?;
            let existing = previous.iter().find(|entry| entry.url == addon.url);
            let capabilities = addon
                .capabilities
                .or_else(|| nova_providers::provider_capabilities(&addon.url))
                .or_else(|| {
                    persisted
                        .iter()
                        .find(|old| old.url == addon.url)
                        .and_then(|old| old.capabilities)
                });
            let mut entry = if let Some(existing) = existing {
                existing.clone()
            } else {
                let manifest = nova_providers::configured_provider_manifest(&addon.url)
                    .or_else(|| read_cached_manifest_for(&addon.url));
                let available = manifest.is_some();
                let manifest = manifest.unwrap_or_else(|| {
                    serde_json::from_value(
                        serde_json::json!({"id":"pending", "version":"0", "name":addon.url}),
                    )
                    .expect("placeholder manifest")
                });
                Installed {
                    url: addon.url.clone(),
                    label: addon.url.clone(),
                    enabled: addon.enabled,
                    configure_ok: addon.configure_ok,
                    manifest,
                    available,
                    generation: 0,
                }
            };
            entry.enabled = addon.enabled;
            // Configure reachability is installation-local, not sync authority.
            entry.configure_ok = existing.map_or(addon.configure_ok, |old| old.configure_ok);
            if !addon.label.trim().is_empty() {
                entry.label = addon.label;
            } else if entry.available {
                entry.label = entry.manifest.name.clone();
            }
            snapshot.push(AddonStore {
                url: entry.url.clone(),
                label: entry.label.clone(),
                enabled: entry.enabled,
                configure_ok: entry.configure_ok,
                capabilities,
            });
            installed.push(entry);
        }
        let pairs: Vec<_> = installed
            .iter()
            .filter(|a| a.available)
            .map(|a| (a.manifest.name.clone(), a.url.clone()))
            .collect();
        let mut labels_changed = false;
        for (entry, label) in installed
            .iter_mut()
            .filter(|a| a.available)
            .zip(unique_labels(&pairs))
        {
            labels_changed |= entry.label != label;
            entry.label = label;
        }
        let local_order: Vec<_> = previous.iter().map(|a| a.url.clone()).collect();
        let ordered = sync::sort_by_synced_order(
            installed.iter().map(|a| a.url.clone()).collect(),
            &local_order,
            order.as_deref().unwrap_or_default(),
        );
        installed.sort_by_key(|a| ordered.iter().position(|url| url == &a.url));
        snapshot.sort_by_key(|a| ordered.iter().position(|url| url == &a.url));
        for (row, entry) in snapshot.iter_mut().zip(&installed) {
            row.label = entry.label.clone();
        }
        let removed = previous
            .iter()
            .filter(|old| !installed.iter().any(|a| a.url == old.url))
            .map(|a| a.url.clone())
            .collect();
        let disabled = previous
            .iter()
            .filter(|old| old.enabled && installed.iter().any(|a| a.url == old.url && !a.enabled))
            .map(|a| a.url.clone())
            .collect();
        Ok(PreparedAddonInventory {
            snapshot,
            installed,
            removed,
            disabled,
            chosen_url,
            labels_changed,
        })
    }
}

impl Bridge {
    pub(super) fn prepare_synced_addons(
        &self,
        desired: Vec<AddonStore>,
        order: Option<Vec<String>>,
    ) -> nova_sync::Result<PreparedAddonInventory> {
        let input = AddonProjectionInput::capture(&self.shared.lock().unwrap());
        input.prepare(desired, order, read_persisted_addons())
    }

    /// Called after the desired snapshot commits. Side effects below either
    /// cannot fail or report their own deferred diagnostics; they never turn a
    /// committed inventory into a failed projection or restore an older view.
    pub(super) fn publish_synced_addons(&self, mut prepared: PreparedAddonInventory) {
        prepared.publish_state(&mut self.shared.lock().unwrap());
        self.finish_synced_addons(prepared, true);
    }

    pub(super) fn finish_synced_addons(
        &self,
        prepared: PreparedAddonInventory,
        synchronous_cleanup: bool,
    ) {
        for url in &prepared.removed {
            revoke_provider_authority(url);
            addon_packages::remove(self, url);
            nova_providers::configure_provider_capabilities(url, Default::default());
            if let Some(app) = self
                .app()
                .filter(|app| app.get_addon_config_url().as_str() == url)
            {
                app.set_addon_config_open(false);
            }
            if synchronous_cleanup {
                delete_cached_manifest_for(url);
            }
        }
        for url in &prepared.disabled {
            revoke_provider_authority(url);
        }
        for addon in &prepared.snapshot {
            self.apply_provider_capabilities(
                &addon.url,
                addon.capabilities.unwrap_or_default(),
                false,
            );
        }
        self.publish_metadata_addons();
        self.refresh_all(true);
        self.apply_addon_rows();
        let pending: Vec<_> = self
            .shared
            .lock()
            .unwrap()
            .installed
            .iter()
            .filter(|a| !a.available)
            .cloned()
            .collect();
        for addon in pending {
            self.fetch_desired_addon(
                addon.url,
                addon.generation,
                addon.enabled,
                Some(addon.label),
            );
        }
        if synchronous_cleanup && prepared.labels_changed {
            sync::notify_addons(&prepared.snapshot);
        }
    }
}

impl Bridge {
    #[cfg(test)]
    pub(super) fn assert_desired_addon_regression(&self) {
        let a = "http://127.0.0.1:1/a";
        let b = "http://127.0.0.1:1/b";
        let generation = self.ensure_desired_addon(a, false, Some(false), Some("A".into()));
        self.ensure_desired_addon(b, true, Some(false), Some("B".into()));
        assert_eq!(
            read_persisted_addons()
                .iter()
                .map(|a| a.url.as_str())
                .collect::<Vec<_>>(),
            vec![a, b]
        );
        assert!(
            self.shared
                .lock()
                .unwrap()
                .installed
                .iter()
                .all(|a| !a.available)
        );
        let manifest = |name: &str| {
            serde_json::from_value::<Manifest>(
                serde_json::json!({"id":name,"version":"1","name":name}),
            )
            .unwrap()
        };
        // Opposite completion order and stale enabled arguments must not alter
        // desired order/flags captured after the fetch started.
        self.install_ok(b.into(), manifest("B"), false, Some(false), None);
        self.install_ok(a.into(), manifest("A"), true, Some(false), None);
        let persisted = read_persisted_addons();
        assert_eq!(
            persisted.iter().map(|a| a.url.as_str()).collect::<Vec<_>>(),
            vec![a, b]
        );
        assert!(!persisted[0].enabled);
        assert!(persisted[1].enabled);
        self.remove_addon_at(0);
        assert!(!self.addon_generation_matches(a, generation));
        self.install_ok(a.into(), manifest("stale"), true, Some(false), None);
        assert_eq!(read_persisted_addons().len(), 1);
        self.ensure_desired_addon(a, true, Some(false), Some("new".into()));
        assert!(!self.addon_generation_matches(a, generation));
    }

    /// Validate + normalise the URL on the main thread, then fetch the
    /// manifest on a worker thread. New UI addons are installed enabled.
    pub(super) fn add_addon(&self, raw: &str) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(app) = self.app().filter(|app| app.get_onboarding_visible()) {
            let Ok(addon) = Addon::new(raw) else {
                app.set_onboarding_error(text::tr("Enter a valid add-on URL.").into());
                return;
            };
            app.set_onboarding_pending_url(addon.base_url().into());
            app.set_onboarding_busy(true);
            app.set_onboarding_error("".into());
        }
        self.install_new(raw, true, None);
    }

    fn onboarding_install_result(&self, url: &str, error: Option<&str>) {
        let Some(app) = self.app() else { return };
        if app.get_onboarding_pending_url().as_str() != url {
            return;
        }
        app.set_onboarding_busy(false);
        app.set_onboarding_pending_url("".into());
        app.set_onboarding_error(error.unwrap_or_default().into());
        if error.is_none() {
            app.set_onboarding_addon_ready(true);
        }
    }

    pub(super) fn invalidate_package_generation(&self, url: &str) {
        revoke_provider_authority(url);
        let mut state = self.shared.lock().unwrap();
        if let Some(addon) = state.installed.iter_mut().find(|addon| addon.url == url) {
            addon.generation = ADDON_GENERATION.fetch_add(1, Ordering::Relaxed);
        }
        state.refreshing.remove(url);
        state.stream_prefetch = Default::default();
    }

    pub(super) fn install_new(&self, raw: &str, enabled: bool, label: Option<String>) {
        if !self.require_profile_management() {
            return;
        }
        let addon = match Addon::new(raw) {
            Ok(a) => a,
            Err(_) => {
                return;
            }
        };
        let base = addon.base_url().to_string();
        {
            let mut state = self.shared.lock().unwrap();
            let dup = state.installed.iter().position(|a| a.url == base);
            if let Some(i) = dup.filter(|&i| state.installed[i].available) {
                // Pasting a URL that is installed but disabled re-enables it.
                if !state.installed[i].enabled {
                    state.installed[i].enabled = true;
                    drop(state);
                    self.persist_installed();
                    self.refresh_all(true);
                } else {
                    drop(state);
                }
                self.onboarding_install_result(&base, None);
                return;
            }
        }

        let generation = self.ensure_desired_addon(&base, enabled, None, label.clone());
        self.fetch_desired_addon(base, generation, enabled, label);
    }

    // The desired inventory already owns this identity and generation. Parse
    // only to obtain the transport URL; never normalize or insert another row.
    fn fetch_desired_addon(
        &self,
        base: String,
        generation: u64,
        enabled: bool,
        label: Option<String>,
    ) {
        if !self.addon_generation_matches(&base, generation) {
            return;
        }
        let Ok(addon) = Addon::new(&base) else { return };

        if base.starts_with("nova-provider://") {
            if let Some(manifest) = nova_providers::configured_provider_manifest(&base) {
                self.install_ok(base, manifest, enabled, Some(false), label);
            }
            return;
        }
        if !self.shared.lock().unwrap().refreshing.insert(base.clone()) {
            return;
        }
        let remote_origin = applying() || self.shared.lock().unwrap().loading_addons;
        let bridge = self.clone();
        let manifest_url = addon.manifest_url();
        crate::web_log("nova: fetching addon manifest");
        net::fetch_bytes(manifest_url, move |result| {
            let bridge2 = bridge.clone();
            // Panic-guarded: a panic inside this UI-thread closure would
            // otherwise kill the event loop (app crash with no message).
            // Log it with the cause.
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if !bridge2.addon_generation_matches(&base, generation) {
                    return;
                }
                bridge2.shared.lock().unwrap().refreshing.remove(&base);
                let _origin = remote_origin.then(ApplyingGuard::new);
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match result {
                        Ok(bytes) => match Addon::parse_manifest(&bytes) {
                            Ok(manifest) => {
                                crate::web_log("nova: addon manifest OK — installing");
                                bridge2.install_ok(
                                    base.clone(),
                                    manifest,
                                    enabled,
                                    None,
                                    label.clone(),
                                );
                                None
                            }
                            Err(e) => Some(text::invalid_manifest(&e.to_string())),
                        },
                        Err(e) => Some(text::addon_unreachable(&e.to_message())),
                    }));
                let msg = match outcome {
                    Ok(None) => return,
                    Ok(Some(msg)) => msg,
                    Err(payload) => {
                        let detail = if let Some(s) = payload.downcast_ref::<String>() {
                            s.clone()
                        } else if let Some(s) = payload.downcast_ref::<&str>() {
                            s.to_string()
                        } else {
                            "unknown panic payload".to_string()
                        };
                        text::install_failed(&detail)
                    }
                };
                bridge2.onboarding_install_result(&base, Some(&msg));
                bridge2.addon_browser_install_error(&base);
                crate::web_log("nova: addon installation failed");
            });
        });
    }

    pub(super) fn ensure_desired_addon(
        &self,
        base: &str,
        enabled: bool,
        configure: Option<bool>,
        label: Option<String>,
    ) -> u64 {
        let generation = {
            let mut state = self.shared.lock().unwrap();
            if let Some(a) = state.installed.iter().find(|a| a.url == base) {
                return a.generation;
            }
            let generation = ADDON_GENERATION.fetch_add(1, Ordering::Relaxed);
            let label = label
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| base.to_string());
            let manifest: Manifest = serde_json::from_value(
                serde_json::json!({"id":"pending","version":"0","name":label}),
            )
            .unwrap();
            state.installed.push(Installed {
                url: base.to_string(),
                label,
                enabled,
                configure_ok: configure,
                manifest,
                available: false,
                generation,
            });
            generation
        };
        self.persist_installed();
        self.apply_addon_rows();
        generation
    }

    fn addon_generation_matches(&self, base: &str, generation: u64) -> bool {
        self.shared
            .lock()
            .unwrap()
            .installed
            .iter()
            .any(|a| a.url == base && a.generation == generation)
    }

    /// Main thread: record a successfully fetched addon, refresh pickers and
    /// persist it (config entry + manifest cache) so the next launch can load
    /// it without touching the network. `configure` is the stored
    /// configure-page verdict (`None` for fresh inserts and legacy entries,
    /// which are probed now and written down).
    pub(super) fn install_ok(
        &self,
        url: String,
        manifest: Manifest,
        _enabled: bool,
        _configure: Option<bool>,
        _label_override: Option<String>,
    ) {
        let manifest = nova_providers::configured_provider_manifest(&url).unwrap_or(manifest);
        let label = {
            let state = self.shared.lock().unwrap();
            let Some(desired) = state.installed.iter().find(|a| a.url == url) else {
                return;
            };
            if desired.label != url && !desired.label.trim().is_empty() {
                desired.label.clone()
            } else {
                let base = manifest.name.clone();
                if state.installed.iter().any(|a| a.label == base) {
                    format!("{base} ({url})")
                } else {
                    base
                }
            }
        };
        {
            let mut state = self.shared.lock().unwrap();
            let Some(entry) = state.installed.iter_mut().find(|a| a.url == url) else {
                return;
            };
            entry.label = label;
            entry.manifest = manifest.clone();
            entry.available = true;
            // Stay on "All addons" so the new addon's catalogs are visible.
            state.chosen_addon = usize::MAX;
        }
        self.onboarding_install_result(&url, None);
        write_cached_manifest_for(&url, &manifest);
        self.persist_installed();
        // Resolve any label collisions deterministically (identical across
        // devices), then refresh.
        self.normalize_addon_labels();
        self.refresh_all(true);
        // Verify the addon's configure page in the background unless a
        // verdict is already written down; the Configure button appears
        // only once a probe answers 2xx.
        if self
            .shared
            .lock()
            .unwrap()
            .installed
            .iter()
            .find(|a| a.url == url)
            .is_some_and(|a| a.configure_ok.is_none())
        {
            self.probe_configure_page(url);
        }
    }

    /// Give duplicate addon names a stable `"$NAME ($URL)"` label. Among
    /// addons sharing a manifest name, the lexicographically smallest URL
    /// keeps the plain name and the rest get the URL suffix, so every device
    /// that has the same set shows identical labels. Returns true when any
    /// label changed.
    pub(super) fn normalize_addon_labels(&self) -> bool {
        let changed = {
            let mut state = self.shared.lock().unwrap();
            let pairs: Vec<(String, String)> = state
                .installed
                .iter()
                .filter(|a| a.available)
                .map(|a| (a.manifest.name.clone(), a.url.clone()))
                .collect();
            let labels = unique_labels(&pairs);
            let mut changed = false;
            for (addon, label) in state
                .installed
                .iter_mut()
                .filter(|a| a.available)
                .zip(labels)
            {
                if addon.label != label {
                    addon.label = label;
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.persist_installed();
            self.apply_addon_rows();
        }
        changed
    }

    /// Background: GET `<base>/configure` and remember whether it serves a
    /// page. A 404 (or any failure) simply leaves the Configure button
    /// hidden; the body is discarded.
    pub(super) fn probe_configure_page(&self, base: String) {
        if base.starts_with("nova-provider://") {
            self.set_configure_state(&base, false);
            return;
        }
        let Some(generation) = self
            .shared
            .lock()
            .unwrap()
            .installed
            .iter()
            .find(|a| a.url == base)
            .map(|a| a.generation)
        else {
            return;
        };
        let url = format!("{}/configure", base.trim_end_matches('/'));
        let bridge = self.clone();
        net::fetch_bytes(url, move |result| {
            let ok = result.is_ok();
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if !bridge.addon_generation_matches(&base, generation) {
                    return;
                }
                let _guard = ApplyingGuard::new(); // reachability is device-local derived state
                bridge.set_configure_state(&base, ok);
            });
        });
    }

    /// Main thread: record a configure-page probe result, write it down,
    /// and refresh the Settings list if the Configure button's visibility
    /// changed.
    pub(super) fn set_configure_state(&self, base: &str, ok: bool) {
        let changed = {
            let mut state = self.shared.lock().unwrap();
            match state.installed.iter_mut().find(|a| a.url == base) {
                Some(a) if a.configure_ok != Some(ok) => {
                    a.configure_ok = Some(ok);
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.persist_installed();
            self.apply_addon_rows();
        }
    }

    /// Applies only source-declared local configuration; remote addons keep
    /// their configuration encoded in their install URL.
    pub(super) fn apply_provider_capabilities(
        &self,
        url: &str,
        config: nova_providers::ProviderCapabilities,
        persist: bool,
    ) {
        if persist && !self.require_profile_management() {
            return;
        }
        if !nova_providers::supports_capability_config(url)
            || (persist
                && !self
                    .shared
                    .lock()
                    .unwrap()
                    .installed
                    .iter()
                    .any(|a| a.url == url))
        {
            return;
        }
        let previous = nova_providers::provider_capabilities(url).unwrap_or_default();
        if previous == config {
            return;
        }
        nova_providers::configure_provider_capabilities(url, config);
        let Some(manifest) = nova_providers::configured_provider_manifest(url) else {
            nova_providers::configure_provider_capabilities(url, previous);
            return;
        };
        revoke_provider_authority(url);
        {
            let mut state = self.shared.lock().unwrap();
            if let Some(entry) = state.installed.iter_mut().find(|a| a.url == url) {
                entry.manifest = manifest;
            }
        }
        // Reject in-flight results from the old inventory even when the new
        // configuration leaves no catalog to trigger another request.
        self.catalog_gen.fetch_add(1, Ordering::Relaxed);
        self.poster_intake.invalidate();
        if previous.streams != config.streams {
            self.clear_streams();
        }
        if persist {
            self.persist_installed();
        }
        self.refresh_all(true);
        if let Some(app) = self.app()
            && app.get_addon_config_url().as_str() == url
        {
            app.set_addon_config_streams(config.streams);
            app.set_addon_config_metadata(config.metadata);
        }
    }

    /// Main thread: install an addon that is already persisted, preferring
    /// its cached manifest. Only when the cache misses is the manifest
    /// re-fetched from the addon server.
    pub(super) fn install_persisted(
        &self,
        url: &str,
        enabled: bool,
        configure: Option<bool>,
        label: Option<String>,
    ) {
        let base = match Addon::new(url) {
            Ok(a) => a.base_url().to_string(),
            Err(_) => return,
        };
        {
            let state = self.shared.lock().unwrap();
            if state.installed.iter().any(|a| a.url == base && a.available) {
                return; // already installed (duplicate entry or UI add)
            }
        }
        let generation = self.ensure_desired_addon(&base, enabled, configure, label.clone());
        if base.starts_with("nova-provider://") {
            if let Some(manifest) = nova_providers::configured_provider_manifest(&base) {
                self.install_ok(base, manifest, enabled, configure, label);
            }
            return;
        }
        match read_cached_manifest_for(&base) {
            Some(manifest) => self.install_ok(base, manifest, enabled, configure, label),
            // Restoring is not a management action: a restricted profile must
            // not get a PIN prompt, and the row is already desired.
            None => self.fetch_desired_addon(base, generation, enabled, label),
        }
    }

    /// Snapshot the installed addons (URLs + enabled flags + configure
    /// verdicts) into the KV store.
    pub(super) fn persist_installed(&self) {
        // While startup or a profile load installs the saved addons one by
        // one, each install would copy every manifest installed so far; the
        // call after loading ends publishes them once.
        if self.shared.lock().unwrap().loading_addons {
            return;
        }
        self.publish_metadata_addons();
        let persisted = read_persisted_addons();
        let addons: Vec<AddonStore> = {
            let state = self.shared.lock().unwrap();
            state
                .installed
                .iter()
                .map(|a| AddonStore {
                    capabilities: nova_providers::provider_capabilities(&a.url).or_else(|| {
                        persisted
                            .iter()
                            .find(|old| old.url == a.url)
                            .and_then(|old| old.capabilities)
                    }),
                    url: a.url.clone(),
                    enabled: a.enabled,
                    configure_ok: a.configure_ok,
                    label: a.label.clone(),
                })
                .collect()
        };
        write_persisted_addons(&addons);
    }

    /// Settings → Addons: flip the enabled flag of the addon at `idx` and
    /// refresh. Disabling the addon currently browsed in Discover drops back
    /// to the merged "All addons" view.
    pub(super) fn toggle_addon(&self, idx: usize) {
        if !self.require_profile_management() {
            // The row switch already flipped optimistically; republish the
            // true state so a refused toggle does not look applied.
            self.apply_addon_rows();
            return;
        }
        let reset_chosen = {
            let mut state = self.shared.lock().unwrap();
            let chosen = state.chosen_addon;
            let Some(entry) = state.installed.get_mut(idx) else {
                return;
            };
            entry.enabled = !entry.enabled;
            let now_enabled = entry.enabled;
            if !now_enabled {
                revoke_provider_authority(&entry.url);
            }
            !now_enabled && chosen == idx
        };
        if reset_chosen {
            let mut state = self.shared.lock().unwrap();
            state.chosen_addon = usize::MAX;
        }
        self.persist_installed();
        self.refresh_all(true);
    }

    /// Settings → Addons: re-fetch the manifest of the addon at `idx` from
    /// its already-known manifest URL and refresh all stored metadata
    /// derived from it (label, manifest + manifest cache, merged catalogs,
    /// configure-page verdict). Keeps the old data on failure.
    pub(super) fn refresh_addon(&self, idx: usize) {
        if !self.require_profile_management() {
            return;
        }
        let (base, generation) = {
            let mut state = self.shared.lock().unwrap();
            let Some(entry) = state.installed.get(idx) else {
                return;
            };
            let base = entry.url.clone();
            let generation = entry.generation;
            if !state.refreshing.insert(base.clone()) {
                return; // a refresh for this addon is already in flight
            }
            (base, generation)
        };
        let manifest_url = match Addon::new(&base) {
            Ok(a) => a.manifest_url(),
            Err(_) => {
                self.shared.lock().unwrap().refreshing.remove(&base);
                crate::web_log("nova: cannot refresh invalid addon URL");
                return;
            }
        };
        self.publish_addon_refresh_state();
        let bridge = self.clone();
        crate::web_log("nova: refreshing addon manifest");
        net::fetch_bytes(manifest_url, move |result| {
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if !bridge.addon_generation_matches(&base, generation) {
                    return;
                }
                match result {
                    Ok(bytes) => match Addon::parse_manifest(&bytes) {
                        Ok(manifest) => bridge.refresh_ok(base, manifest),
                        Err(_) => {
                            bridge.shared.lock().unwrap().refreshing.remove(&base);
                            bridge.publish_addon_refresh_state();
                            crate::web_log("nova: invalid refreshed addon manifest");
                        }
                    },
                    Err(_) => {
                        bridge.shared.lock().unwrap().refreshing.remove(&base);
                        bridge.publish_addon_refresh_state();
                        crate::web_log("nova: addon refresh request failed");
                    }
                }
            });
        });
    }

    /// Main thread: apply a re-fetched manifest to the installed addon at
    /// `base`, refreshing everything stored from it.
    pub(super) fn refresh_ok(&self, base: String, manifest: Manifest) {
        let manifest = nova_providers::configured_provider_manifest(&base).unwrap_or(manifest);
        {
            let mut state = self.shared.lock().unwrap();
            state.refreshing.remove(&base);
            // An explicit refresh may retry a logo that failed earlier.
            if let Some(url) = manifest.logo.as_deref() {
                state.addon_logo_requested.remove(url);
            }
            let Some(pos) = state.installed.iter().position(|a| a.url == base) else {
                return;
            };
            // Only re-derive the label when the manifest name actually
            // changed; otherwise keep the current (possibly synced) label.
            let name_changed = state.installed[pos].manifest.name != manifest.name;
            let wanted = manifest.name.clone();
            let taken: Vec<String> = state
                .installed
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != pos)
                .map(|(_, a)| a.label.clone())
                .collect();
            let entry = &mut state.installed[pos];
            if name_changed {
                entry.label = if taken.contains(&wanted) {
                    format!("{wanted} ({base})")
                } else {
                    wanted
                };
            }
            entry.manifest = manifest.clone();
            entry.available = true;
        }
        write_cached_manifest_for(&base, &manifest);
        self.persist_installed();
        self.normalize_addon_labels();
        // The configure page may have appeared or gone; re-verify (writes
        // the verdict down and refreshes the list on change).
        self.probe_configure_page(base);
        self.refresh_all(true);
    }

    /// Settings → Addons: remove (uninstall) the addon at `idx`.
    pub(super) fn remove_addon_at(&self, idx: usize) {
        if !self.require_profile_management() {
            return;
        }
        let removed_url = {
            let mut state = self.shared.lock().unwrap();
            // A stale index must never uninstall a different addon.
            if idx >= state.installed.len() {
                return;
            }
            let removed = state.installed.remove(idx);
            state.refreshing.remove(&removed.url);
            if state.chosen_addon != usize::MAX {
                if state.chosen_addon == idx {
                    // The removed addon was the one being browsed.
                    state.chosen_addon = usize::MAX;
                } else if state.chosen_addon > idx {
                    state.chosen_addon -= 1; // later addons shifted down
                }
            }
            removed.url
        };
        revoke_provider_authority(&removed_url);
        addon_packages::remove(self, &removed_url);
        nova_providers::configure_provider_capabilities(&removed_url, Default::default());
        if let Some(app) = self.app()
            && app.get_addon_config_url().as_str() == removed_url
        {
            app.set_addon_config_open(false);
        }
        delete_cached_manifest_for(&removed_url);
        self.persist_installed();
        // A removed duplicate may free the plain name for a remaining addon.
        self.normalize_addon_labels();
        self.refresh_all(true);
    }

    /// Settings → Addons: move the addon at `idx` by `delta` slots (-1 = up,
    /// +1 = down). Order drives picker/filter/stream precedence and syncs
    /// across devices via the `order` record. The browsed addon is tracked
    /// by URL so `chosen_addon` survives the shift.
    pub(super) fn move_addon(&self, idx: usize, delta: i32) {
        if !self.require_profile_management() {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            let chosen_url = (state.chosen_addon != usize::MAX)
                .then(|| {
                    state
                        .installed
                        .get(state.chosen_addon)
                        .map(|a| a.url.clone())
                })
                .flatten();
            let Some(_) = Self::move_item(&mut state.installed, idx, delta) else {
                return;
            };
            if let Some(url) = chosen_url {
                state.chosen_addon = state
                    .installed
                    .iter()
                    .position(|a| a.url == url)
                    .unwrap_or(usize::MAX);
            }
        }
        self.persist_installed();
        self.apply_addon_rows();
        self.refresh_all(true);
    }

    /// Rebuild picker lists from the chosen addon's manifest and reload.
    pub(super) fn refresh_all(&self, load: bool) {
        self.publish_metadata_addons();
        self.retry_pending_artwork();
        let app = match self.app() {
            Some(a) => a,
            None => return,
        };
        if app.get_show_library() {
            // Fill missing metadata when a Library was opened before its
            // manifests were ready. Complete cached entries remain untouched.
            self.prefetch_library_meta();
        }

        self.refresh_saved_episode_metadata();
        let mut state = self.shared.lock().unwrap();

        // The picker and its definitions use the same browse inventory. A
        // removed/disabled source, or one losing its catalogs after refresh,
        // falls back to All rather than leaving an invisible selection.
        let addon_count = state.installed.len();
        let browse_idxs = discover_addon_indices(&state.installed);
        if state.chosen_addon != usize::MAX && !browse_idxs.contains(&state.chosen_addon) {
            state.chosen_addon = usize::MAX;
        }
        let enabled_idxs: Vec<usize> = state
            .installed
            .iter()
            .enumerate()
            .filter(|(_, a)| a.enabled)
            .map(|(i, _)| i)
            .collect();

        // Remember the selection by identity: background refreshes (synced
        // addon edits, late manifests, package activation) rebuild these
        // definitions and must not throw the user back to the first catalog.
        let selected = state.type_defs.get(state.chosen_type).and_then(|t| {
            t.catalogs
                .get(state.chosen_catalog)
                .map(|c| (t.type_.clone(), c.addon_url.clone(), c.id.clone()))
        });
        let selected_type = selected.as_ref().map(|(type_, ..)| type_.clone());
        let selected_genre = state.chosen_genre.clone();

        // Rebuild type/catalog definitions from the active addon.
        state.type_defs.clear();
        if state.chosen_addon == usize::MAX && !browse_idxs.is_empty() {
            // "All addons" — merge catalogs from every enabled addon.
            state.type_defs = build_merged_type_defs(&state.installed);
        } else if state.chosen_addon < addon_count {
            let manifest = &state.installed[state.chosen_addon].manifest;
            let label = state.installed[state.chosen_addon].label.clone();
            state.type_defs =
                build_type_defs(manifest, &label, &state.installed[state.chosen_addon].url);
        }
        let restored = selected.and_then(|(type_, addon_url, id)| {
            let type_index = state.type_defs.iter().position(|t| t.type_ == type_)?;
            let catalog_index = state.type_defs[type_index]
                .catalogs
                .iter()
                .position(|c| c.addon_url == addon_url && c.id == id)?;
            Some((type_index, catalog_index))
        });
        let kept_selection = restored.is_some();
        // A source without this catalog still opens on the same type.
        let (chosen_type, chosen_catalog) = restored.unwrap_or_else(|| {
            let same = |t: &TypeDef| selected_type.as_ref() == Some(&t.type_);
            (state.type_defs.iter().position(same).unwrap_or(0), 0)
        });
        state.chosen_type = chosen_type;
        state.chosen_catalog = chosen_catalog;
        state.chosen_genre = if kept_selection
            && state.type_defs[chosen_type].catalogs[chosen_catalog]
                .genre_options
                .contains(&selected_genre)
        {
            selected_genre
        } else {
            String::new()
        };
        // Nothing to reload when the same catalog stays selected and loaded.
        let keep_grid = kept_selection && !state.previews.is_empty();
        let has_grid_source = !state.type_defs.is_empty();

        // Collect the model contents while holding the lock.
        let mut addon_names: Vec<SharedString> = Vec::new();
        if !browse_idxs.is_empty() {
            addon_names.push(SharedString::from(text::tr("All addons")));
        }
        for i in &browse_idxs {
            addon_names.push(SharedString::from(&state.installed[*i].label));
        }
        let type_names: Vec<SharedString> = state
            .type_defs
            .iter()
            .map(|t| SharedString::from(&t.label))
            .collect();
        let catalog_names: Vec<SharedString> = state
            .type_defs
            .get(chosen_type)
            .map(|t| {
                t.catalogs
                    .iter()
                    .map(|c| SharedString::from(&c.label))
                    .collect()
            })
            .unwrap_or_default();

        let hint = if enabled_idxs.is_empty() {
            if addon_count == 0 && !state.loading_addons {
                text::tr("No addons installed yet — add one in Settings → Addons.").to_string()
            } else if addon_count > 0 && !state.loading_addons {
                text::tr("All addons are disabled — enable one in Settings → Addons.").to_string()
            } else {
                text::tr("Loading configured add-ons…").to_string()
            }
        } else if !has_grid_source {
            text::no_browsable_catalogs(&state.installed[enabled_idxs[0]].label)
        } else {
            String::new()
        };

        let chosen_addon = state.chosen_addon;
        if !load && !keep_grid {
            state.previews.clear();
        }
        drop(state);

        app.set_addon_names(Rc::new(VecModel::from(addon_names)).into());
        app.set_type_names(Rc::new(VecModel::from(type_names)).into());
        app.set_catalog_names(Rc::new(VecModel::from(catalog_names)).into());
        self.apply_addon_rows();
        // Local or synced addon ordering also applies to an already-open
        // Detail stream request, including snapshots still arriving.
        if self.shared.lock().unwrap().modal_item.is_some() {
            self.apply_stream_filter();
        }
        // Picker positions are over browse sources, not installed indices.
        // "All addons" = 0, others = position in the browse list + 1.
        let addon_combo_idx = if chosen_addon == usize::MAX {
            0
        } else {
            browse_idxs
                .iter()
                .position(|&i| i == chosen_addon)
                .map(|p| p + 1)
                .unwrap_or(0)
        };
        app.set_addon_combo_idx(if !browse_idxs.is_empty() {
            addon_combo_idx as i32
        } else {
            -1
        });
        app.set_type_combo_idx(chosen_type as i32);
        app.set_catalog_combo_idx(chosen_catalog as i32);
        self.apply_catalog_labels_to_ui();
        self.apply_genre_selection_to_ui();
        self.apply_search_support_to_ui();
        self.refresh_search_filters();
        self.apply_home_catalog_rows();
        self.invalidate_home_showcase();
        self.invalidate_home_catalog_rows();
        // Membership changes apply to cached Home content even while Settings
        // is open, and generation guards reject the outgoing addon requests.
        // During startup, saved Home preferences are restored after addons.
        // Refreshing against the temporary defaults would prune their caches.
        if !self.shared.lock().unwrap().loading_addons {
            self.ensure_home_showcase_loaded();
            self.ensure_home_catalog_rows_loaded();
        }

        // A selected catalog that survived the rebuild keeps its pages.
        if keep_grid {
            return;
        }
        if load && has_grid_source {
            self.load_catalog();
        } else {
            let mut state = self.shared.lock().unwrap();
            state.previews.clear();
            drop(state);
            app.set_catalog(Rc::new(VecModel::<MediaCard>::from(vec![])).into());
            app.set_empty_hint(SharedString::from(hint));
        }
    }

    /// Refresh only localized Discover picker text. `refresh_all` also resets
    /// selection and loads a catalog, so it is not appropriate for a language
    /// change while the user is already browsing.
    pub(super) fn refresh_addon_picker_language_text(&self) {
        let Some(app) = self.app() else { return };
        let (names, empty_hint, combo_index) = {
            let state = self.shared.lock().unwrap();
            let enabled: Vec<&Installed> = state.installed.iter().filter(|a| a.enabled).collect();
            let browse_idxs = discover_addon_indices(&state.installed);
            let mut names =
                Vec::with_capacity(browse_idxs.len() + usize::from(!browse_idxs.is_empty()));
            if !browse_idxs.is_empty() {
                names.push(SharedString::from(text::tr("All addons")));
            }
            names.extend(
                browse_idxs
                    .iter()
                    .map(|&index| SharedString::from(&state.installed[index].label)),
            );

            let hint = if enabled.is_empty() {
                if state.installed.is_empty() && !state.loading_addons {
                    text::tr("No addons installed yet — add one in Settings → Addons.").to_string()
                } else if !state.installed.is_empty() && !state.loading_addons {
                    text::tr("All addons are disabled — enable one in Settings → Addons.")
                        .to_string()
                } else {
                    text::tr("Loading configured add-ons…").to_string()
                }
            } else if state.type_defs.is_empty() {
                text::no_browsable_catalogs(&enabled[0].label)
            } else {
                text::tr("No results for this selection.").to_string()
            };
            let combo_index = if browse_idxs.is_empty() {
                -1
            } else {
                browse_idxs
                    .iter()
                    .position(|&index| index == state.chosen_addon)
                    .map_or(0, |position| (position + 1) as i32)
            };
            (names, hint, combo_index)
        };
        app.set_addon_names(Rc::new(VecModel::from(names)).into());
        app.set_addon_combo_idx(combo_index);
        app.set_empty_hint(SharedString::from(empty_hint));
    }

    /// The addon's web configuration page (`<addon base>/configure`, e.g.
    /// https://torrentio.strem.fun/configure). Only returned once a probe
    /// of that URL has answered 2xx (see `probe_configure_page`) — addons
    /// without a configure page get no Configure button instead of a dead
    /// browser tab. Empty otherwise.
    pub(super) fn addon_config_url(installed: &Installed) -> String {
        if nova_providers::supports_provider_configuration(&installed.url) {
            return installed.url.clone();
        }
        if installed.configure_ok == Some(true) {
            let base = installed.url.trim_end_matches('/');
            if base.starts_with("http://") || base.starts_with("https://") {
                return format!("{base}/configure");
            }
        }
        String::new()
    }

    /// Move the item at `idx` by `delta` slots, clamping at the ends.
    /// Returns the new index, or `None` when nothing moved (short list,
    /// out of range, or clamped to a standstill).
    pub(crate) fn move_item<T>(items: &mut Vec<T>, idx: usize, delta: i32) -> Option<usize> {
        let len = items.len();
        if len < 2 || idx >= len {
            return None;
        }
        let new_idx = (idx as i32 + delta).clamp(0, len as i32 - 1) as usize;
        if new_idx == idx {
            return None;
        }
        let item = items.remove(idx);
        items.insert(new_idx, item);
        Some(new_idx)
    }

    /// Publish only active sources to the worker-side metadata service.
    pub(super) fn publish_metadata_addons(&self) {
        let addons = self
            .shared
            .lock()
            .unwrap()
            .installed
            .iter()
            .filter(|a| a.enabled && a.available)
            .map(|a| nova_providers::MetadataAddon {
                url: a.url.clone(),
                manifest: a.manifest.clone(),
            })
            .collect();
        nova_providers::configure_metadata_addons(addons);
    }

    /// Resolve a filtered UI row by URL, never by its displayed position in
    /// the full installed list. Filtering must not redirect destructive actions.
    pub(super) fn installed_row_index(&self, visible: usize) -> Option<usize> {
        let url = self.app()?.get_addon_rows().row_data(visible)?.url;
        installed_index_for_url(&self.shared.lock().unwrap().installed, url.as_str())
    }

    /// Keep each refresh animation on its existing card instead of rebuilding
    /// the list, losing focus and restarting unrelated card state.
    fn publish_addon_refresh_state(&self) {
        let Some(app) = self.app() else { return };
        let refreshing = self.shared.lock().unwrap().refreshing.clone();
        let rows = app.get_addon_rows();
        for (index, mut row) in rows.iter().enumerate() {
            let busy = refreshing.contains(row.url.as_str());
            if row.busy != busy {
                row.busy = busy;
                rows.set_row_data(index, row);
            }
        }
    }

    /// Mirror matching installed addons, including disabled ones, to Settings.
    pub(super) fn apply_addon_rows(&self) {
        self.apply_addon_browser_rows();
        self.publish_metadata_addons();
        self.refresh_catalog_grouping_settings();
        self.refresh_catalog_grouping_policy();
        let Some(app) = self.app() else {
            return;
        };
        let logo_requests = {
            let mut shared = self.shared.lock().unwrap();
            let urls: std::collections::HashSet<String> = shared
                .installed
                .iter()
                .filter_map(|addon| addon.manifest.logo.clone())
                .filter(|url| {
                    !url.is_empty()
                        && decoded_cache_get(&image_cache_key(url, ImageUse::Fixed(None))).is_none()
                })
                .collect();
            urls.into_iter()
                .filter(|url| shared.addon_logo_requested.insert(url.clone()))
                .collect::<Vec<_>>()
        };
        app.set_cinemeta_installed(
            self.shared
                .lock()
                .unwrap()
                .installed
                .iter()
                .any(|addon| addon.url == DEFAULT_ADDON),
        );
        let query = app.get_addon_search_text().trim().to_lowercase();
        let filter = app.get_addon_capability_filter();
        let shared = self.shared.lock().unwrap();
        app.global::<crate::SettingsBridge>()
            .set_addon_capability_counts(slint::ModelRc::new(VecModel::from_iter((0..5).map(
                |filter| {
                    shared
                        .installed
                        .iter()
                        .filter(|addon| addon_matches(addon, &query, filter))
                        .count() as i32
                },
            ))));
        let rows = shared
            .installed
            .iter()
            .filter(|a| addon_matches(a, &query, filter))
            .map(|a| AddonRow {
                label: SharedString::from(&a.label),
                initial: a
                    .label
                    .trim_start()
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string()
                    .into(),
                logo: a
                    .manifest
                    .logo
                    .as_deref()
                    .and_then(|url| decoded_cache_get(&image_cache_key(url, ImageUse::Fixed(None))))
                    .map(Image::from_rgba8)
                    .unwrap_or_default(),
                url: SharedString::from(&a.url),
                enabled: a.enabled,
                busy: shared.refreshing.contains(&a.url),
                config_url: SharedString::from(Self::addon_config_url(a)),
                capabilities: SharedString::from(
                    match nova_providers::provider_capabilities(&a.url) {
                        Some(config) if config.metadata && config.streams => {
                            text::tr("Metadata and streams")
                        }
                        Some(config) if config.metadata => text::tr("Metadata"),
                        Some(config) if config.streams => text::tr("Streams for other sources"),
                        Some(_) => text::tr("No capabilities enabled"),
                        None if a.url.starts_with("nova-provider://") && !a.available => {
                            text::tr("Addon package unavailable on this device")
                        }
                        None => "",
                    },
                ),
            })
            .collect::<Vec<_>>();
        drop(shared);
        if let Some(rows) =
            settings::update_control_rows(app.get_addon_rows(), rows, |old, new| old.url == new.url)
        {
            app.set_addon_rows(rows);
        }
        for url in logo_requests {
            let bridge = self.clone();
            // Use the shared transport so Android also warms the decoded cache.
            let revision = image_settings_revision();
            net::fetch_image(url.clone(), ImageUse::Fixed(None), move |pixels| {
                let loaded = pixels.is_some();
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    if loaded || image_settings_revision() != revision {
                        bridge
                            .shared
                            .lock()
                            .unwrap()
                            .addon_logo_requested
                            .remove(&url);
                    }
                    if image_settings_revision() == revision {
                        bridge.apply_addon_rows();
                    }
                });
            });
        }
    }

    /// Settings → Addons: copy the addon's install URL. The row prints only the
    /// addon's name, so this is where the URL (still carried by the row model)
    /// stays reachable.
    pub(super) fn addon_copy_link(&self, url: &str) {
        if !url.is_empty() {
            copy_to_clipboard(url);
        }
    }
}

#[allow(dead_code)]
#[cfg(feature = "desktop")]
pub(crate) fn manifest_cache_dir(dir: &Path) -> PathBuf {
    dir.join("manifests")
}
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn manifest_cache_path(dir: &Path, url: &str) -> PathBuf {
    manifest_cache_dir(dir).join(format!("{:016x}.json", fnv1a(url.as_bytes())))
}
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn read_cached_manifest(dir: &Path, url: &str) -> Option<Manifest> {
    let text = fs::read_to_string(manifest_cache_path(dir, url)).ok()?;
    serde_json::from_str(&text).ok()
}
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn write_cached_manifest(dir: &Path, url: &str, manifest: &Manifest) {
    if fs::create_dir_all(manifest_cache_dir(dir)).is_err() {
        eprintln!("nova: could not create manifest cache dir");
        return;
    }
    let contents = match serde_json::to_string_pretty(manifest) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("nova: could not serialise manifest: {e}");
            return;
        }
    };
    if let Err(e) = atomic_write(&manifest_cache_path(dir, url), &contents) {
        eprintln!("nova: could not write manifest cache: {e}");
    }
}
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn delete_cached_manifest(dir: &Path, url: &str) {
    let _ = fs::remove_file(manifest_cache_path(dir, url));
}
/// Persisted addons (URL + enabled flag + configure verdict + label) from the
/// KV store (empty when absent/unreadable).
pub(crate) fn read_persisted_addons() -> Vec<AddonStore> {
    read_json::<Vec<AddonStore>>("addons").unwrap_or_default()
}
/// Snapshot the installed addons into the KV store and mirror them into the
/// sync store.
pub(crate) fn write_persisted_addons(addons: &[AddonStore]) {
    write_json("addons", addons);
    if !applying() {
        notify_addons(addons);
    }
}
pub(crate) fn manifest_key(url: &str) -> String {
    format!("manifest:{url}")
}
pub(crate) fn read_cached_manifest_for(url: &str) -> Option<Manifest> {
    read_json::<Manifest>(&manifest_key(url))
}
pub(crate) fn write_cached_manifest_for(url: &str, manifest: &Manifest) {
    write_json(&manifest_key(url), manifest);
}
pub(crate) fn delete_cached_manifest_for(url: &str) {
    storage::remove(&manifest_key(url));
}
pub(crate) fn configured_addon_urls() -> Vec<String> {
    {
        let mut urls: Vec<String> = Vec::new();

        if let Ok(env) = std::env::var("NOVA_ADDONS") {
            for part in env.split(',') {
                let part = part.trim();
                if !part.is_empty() {
                    urls.push(part.to_string());
                }
            }
        }

        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            if arg == "--addon" {
                if let Some(url) = args.next() {
                    urls.push(url);
                }
            } else if let Some(url) = arg.strip_prefix("--addon=") {
                urls.push(url.to_string());
            }
        }

        urls
    }
}

/// Compute unique display labels for `(manifest_name, url)` pairs: within a
/// group of addons sharing a manifest name, the lexicographically smallest
/// URL keeps the plain name and the rest get `"$NAME ($URL)"`. Deterministic,
/// so every device with the same set derives identical labels.
pub(crate) fn unique_labels(pairs: &[(String, String)]) -> Vec<String> {
    let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (name, _)) in pairs.iter().enumerate() {
        groups.entry(name.as_str()).or_default().push(i);
    }
    let mut labels: Vec<String> = pairs.iter().map(|(name, _)| name.clone()).collect();
    for indices in groups.values_mut() {
        if indices.len() < 2 {
            continue;
        }
        indices.sort_by(|&a, &b| pairs[a].1.cmp(&pairs[b].1));
        for (rank, &i) in indices.iter().enumerate() {
            if rank > 0 {
                labels[i] = format!("{} ({})", pairs[i].0, pairs[i].1);
            }
        }
    }
    labels
}

#[cfg(test)]
mod label_tests {
    use super::unique_labels;

    #[test]
    fn duplicate_names_get_url_suffix_by_smallest_url() {
        let pairs = vec![
            ("Torrentio".to_string(), "https://b.example".to_string()),
            ("Torrentio".to_string(), "https://a.example".to_string()),
            ("Cinemeta".to_string(), "https://c.example".to_string()),
        ];
        let labels = unique_labels(&pairs);
        // Smallest URL (a.example) keeps the plain name.
        assert_eq!(labels[1], "Torrentio");
        assert_eq!(labels[0], "Torrentio (https://b.example)");
        // Unique names stay plain.
        assert_eq!(labels[2], "Cinemeta");
    }

    #[test]
    fn labels_are_deterministic_across_orderings() {
        let a = vec![
            ("X".to_string(), "https://1".to_string()),
            ("X".to_string(), "https://2".to_string()),
        ];
        let b = vec![
            ("X".to_string(), "https://2".to_string()),
            ("X".to_string(), "https://1".to_string()),
        ];
        // Same URL->label mapping regardless of input order.
        let la = unique_labels(&a);
        let lb = unique_labels(&b);
        assert_eq!(la[0], lb[1]);
        assert_eq!(la[1], lb[0]);
    }
}

#[cfg(test)]
mod move_tests {
    use super::Bridge;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn move_up_down_and_clamp() {
        let mut items = v(&["a", "b", "c"]);
        assert_eq!(Bridge::move_item(&mut items, 1, -1), Some(0));
        assert_eq!(items, v(&["b", "a", "c"]));
        assert_eq!(Bridge::move_item(&mut items, 0, 5), Some(2));
        assert_eq!(items, v(&["a", "c", "b"]));
        assert_eq!(Bridge::move_item(&mut items, 2, 1), None);
        assert_eq!(items, v(&["a", "c", "b"]));
    }

    #[test]
    fn move_rejects_degenerate() {
        let mut one = v(&["a"]);
        assert_eq!(Bridge::move_item(&mut one, 0, 1), None);
        let mut empty: Vec<String> = Vec::new();
        assert_eq!(Bridge::move_item(&mut empty, 0, -1), None);
        let mut items = v(&["a", "b"]);
        assert_eq!(Bridge::move_item(&mut items, 7, -1), None);
        assert_eq!(items, v(&["a", "b"]));
    }
}

pub(crate) fn discover_addon_indices(installed: &[Installed]) -> Vec<usize> {
    installed
        .iter()
        .enumerate()
        .filter(|(_, addon)| addon.enabled && browsable_catalogs(&addon.manifest).next().is_some())
        .map(|(index, _)| index)
        .collect()
}

fn addon_matches(addon: &Installed, query: &str, filter: i32) -> bool {
    let haystack = format!(
        "{} {} {} {}",
        addon.label,
        addon.url,
        addon.manifest.name,
        addon.manifest.description.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    let matches_text = query.split_whitespace().all(|term| haystack.contains(term));
    matches_text
        && match filter {
            1 => addon.manifest.has_catalogs(),
            2 => addon.manifest.has_meta(),
            3 => addon.manifest.has_streams(),
            4 => addon.manifest.has_subtitles(),
            _ => true,
        }
}

fn installed_index_for_url(installed: &[Installed], url: &str) -> Option<usize> {
    installed.iter().position(|a| a.url == url)
}

#[cfg(test)]
mod addon_filter_tests {
    use super::*;
    fn addon(
        label: &str,
        url: &str,
        resources: serde_json::Value,
        catalogs: serde_json::Value,
    ) -> Installed {
        Installed {label:label.into(),url:url.into(),enabled:false,available:true,configure_ok:Some(false),generation:1,manifest:serde_json::from_value(serde_json::json!({"id":label,"name":label,"version":"1","description":"Anime metadata","resources":resources,"catalogs":catalogs,"types":["series"]})).unwrap()}
    }
    #[test]
    fn filters_keep_disabled_addons_and_use_manifest_capabilities() {
        let metadata = addon(
            "Anime",
            "https://anime.example",
            serde_json::json!(["meta", "catalog"]),
            serde_json::json!([{"id":"search","name":"Search","type":"series","extra":[{"name":"search"}]}]),
        );
        assert!(addon_matches(&metadata, "anime metadata", 1));
        assert!(addon_matches(&metadata, "anime.example", 2));
        assert!(!addon_matches(&metadata, "", 3));
        assert!(!addon_matches(&metadata, "missing", 0));
        let streams = addon(
            "Streams",
            "https://streams.example",
            serde_json::json!(["stream"]),
            serde_json::json!([]),
        );
        assert!(addon_matches(&streams, "", 3));
        assert!(!addon_matches(&streams, "", 1));
        // A catalog without search belongs to the catalogs too.
        let browse = addon(
            "Browse",
            "https://browse.example",
            serde_json::json!(["catalog"]),
            serde_json::json!([{"id":"top","name":"Top","type":"series"}]),
        );
        assert!(addon_matches(&browse, "", 1));
    }
    #[test]
    fn filtered_row_actions_resolve_identity_after_reordering_and_removal() {
        let first = addon(
            "First",
            "https://one.example",
            serde_json::json!(["stream"]),
            serde_json::json!([]),
        );
        let second = addon(
            "Second",
            "https://two.example",
            serde_json::json!(["meta"]),
            serde_json::json!([]),
        );
        let mut installed = vec![first, second];
        let filtered = installed
            .iter()
            .filter(|a| addon_matches(a, "", 2))
            .map(|a| a.url.clone())
            .collect::<Vec<_>>();
        assert_eq!(installed_index_for_url(&installed, &filtered[0]), Some(1));
        installed.swap(0, 1);
        assert_eq!(installed_index_for_url(&installed, &filtered[0]), Some(0));
        installed.remove(0);
        assert_eq!(installed_index_for_url(&installed, &filtered[0]), None);
    }
}

#[cfg(test)]
mod capability_store_tests {
    use super::AddonStore;
    #[test]
    fn old_installs_and_all_capability_combinations_round_trip() {
        let old: AddonStore =
            serde_json::from_str(r#"{"url":"nova-provider://anikoto","enabled":true}"#).unwrap();
        assert_eq!(
            old.capabilities.unwrap_or_default(),
            nova_providers::ProviderCapabilities::default()
        );
        for streams in [false, true] {
            for metadata in [false, true] {
                let config = nova_providers::ProviderCapabilities { streams, metadata };
                let stored = AddonStore {
                    capabilities: Some(config),
                    ..old.clone()
                };
                let restored: AddonStore =
                    serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
                assert_eq!(restored.capabilities, Some(config));
                assert_eq!(restored.url, old.url);
                assert!(restored.enabled);
            }
        }
    }
}
