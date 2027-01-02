//! The Sync settings page: status, pairing, invites and device name.
use super::*;

impl Bridge {
    /// Refresh the Settings → Sync readout from the engine (enable flag,
    /// identity, peers, status line).
    pub(in crate::app) fn sync_status_to_ui(&self) {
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

    pub(super) fn set_sync_notice(&self, notice: SyncNotice) {
        let rendered = notice.render();
        *self.account.sync_link_notice.lock().unwrap() = Some(notice);
        if let Some(app) = self.app() {
            app.set_sync_link_notice(SharedString::from(rendered));
        }
    }

    /// Re-render the latest one-off sync notice using the selected language.
    pub(in crate::app) fn refresh_sync_link_notice(&self) {
        let notice = self.account.sync_link_notice.lock().unwrap().clone();
        if let (Some(notice), Some(app)) = (notice, self.app()) {
            app.set_sync_link_notice(SharedString::from(notice.render()));
        }
    }

    /// Settings → Sync: the enable toggle flipped. Persists the flag and
    /// starts/stops the engine.
    pub(in crate::app) fn sync_set_enabled(&self, enabled: bool) {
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
    pub(in crate::app) fn sync_add_peer(&self, id: &str) {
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
    pub(in crate::app) fn sync_remove_peer(&self, id: &str) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            engine.remove_peer(id);
        }
        self.sync_status_to_ui();
    }

    /// Settings → Sync: "Sync now".
    pub(in crate::app) fn sync_now(&self) {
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
    pub(in crate::app) fn sync_copy_identity(&self) {
        if !self.require_profile_management() {
            return;
        }
        if let Some(engine) = nova_sync::engine() {
            copy_to_clipboard(&engine.identity());
        }
    }

    /// Pairing event from the engine (UI thread).
    pub(in crate::app) fn sync_pair_event(&self, event: nova_sync::PairEvent) {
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
    pub(in crate::app) fn sync_respond_pair(&self, id: &str, accept: bool) {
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
    pub(in crate::app) fn sync_device_name_edited(&self, name: &str) {
        if !self.require_profile_management() {
            return;
        }
        let mut settings = nova_sync::read_settings();
        settings.device_name = name.trim().to_string();
        nova_sync::write_settings(&settings);
    }

    /// Settings → Sync: the "ask before accepting" toggle flipped.
    pub(in crate::app) fn sync_pair_confirm_changed(&self, confirm: bool) {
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
    pub(in crate::app) fn sync_local_discovery_changed(&self, enabled: bool) {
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
    pub(in crate::app) fn sync_interval_picked(&self, index: i32) {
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
    pub(in crate::app) fn sync_background_changed(&self, enabled: bool) {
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
    pub(in crate::app) fn sync_create_invite(&self) {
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
    pub(in crate::app) fn sync_cancel_invite(&self, id: &str) {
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
    pub(in crate::app) fn sync_copy_ticket(&self, ticket: &str) {
        if !self.require_profile_management() {
            return;
        }
        copy_to_clipboard(ticket);
    }

    /// Settings → Sync: join another device with an invite ticket.
    pub(in crate::app) fn sync_join_invite(&self, ticket: &str) {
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
    pub(in crate::app) fn sync_scan_qr(&self) {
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
pub(super) fn sync_status_text(status: &nova_sync::SyncStatus) -> String {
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

pub(super) fn sync_status_with_packages(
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
