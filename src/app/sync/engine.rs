//! Starting, attaching and stopping the sync endpoint.
use super::*;

#[cfg(any(test, all(target_os = "android", not(feature = "desktop"))))]
pub(in crate::app) fn retire_sync_request(current: &AtomicU64, owned: u64) {
    if owned != 0 {
        let _ = current.compare_exchange(owned, owned + 1, Ordering::AcqRel, Ordering::Acquire);
    }
}

#[cfg(any(test, all(target_os = "android", not(feature = "desktop"))))]
pub(super) fn release_sync_request(
    current: u64,
    requested: u64,
    explicitly_disabled: bool,
) -> bool {
    current == requested || explicitly_disabled
}

impl Bridge {
    pub(in crate::app) fn start_sync(&self) {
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
    pub(super) fn start_sync_android(&self, restart: bool) {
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
    pub(in crate::app) fn stop_sync(&self) {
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
