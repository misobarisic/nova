//! Application entry point: window setup and callback wiring.
use super::*;
use crate::startup_trace;

mod wiring;

/// Nav index of the page currently shown: 0 Home, 1 Discover, 2 Library,
/// 3 More (including Settings/About), 4 Calendar, 5 Downloads (Discover is the fallback).
fn current_nav(app: &AppWindow) -> i32 {
    if app.get_more_open() || app.get_show_settings() || app.get_show_about() {
        3
    } else if app.get_show_calendar() {
        4
    } else if app.get_show_downloads() {
        5
    } else if app.get_show_home() {
        0
    } else if app.get_show_library() {
        2
    } else {
        1
    }
}

/// Publish selection feedback before Rust changes page flags. AppWindow owns
/// More origins and transition cancellation; persistent family chrome also
/// observes selection changes directly, while rebuilt bars consume `from`.
fn note_nav_switch(bridge: &Bridge, next: i32) -> bool {
    let Some(app) = bridge.app() else {
        return false;
    };
    if app.get_profiles_require_selection() {
        return false;
    }
    let from = current_nav(&app);
    bridge.remote_disconnect();
    bridge.cancel_pending_for_navigation();
    app.set_show_calendar(false);
    app.set_show_downloads(false);
    if from != next {
        app.global::<crate::NavState>().set_from(from);
    }
    true
}

/// Connect every root destination to its production Bridge behavior. Global
/// rail callbacks enter AppWindow's canonical route before refreshing models,
/// so mouse and keyboard destinations both clear pending More returns.
pub(super) fn wire_page_navigation(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_library_picked(move || {
        if !note_nav_switch(&b, 2) {
            return;
        }
        b.show_library_page();
    });

    let b = bridge.clone();
    app.on_discover_picked(move || {
        if !note_nav_switch(&b, 1) {
            return;
        }
        b.show_discover_page();
    });

    let b = bridge.clone();
    app.on_home_picked(move || {
        if !note_nav_switch(&b, 0) {
            return;
        }
        b.show_home_page();
    });

    let b = bridge.clone();
    app.on_settings_picked(move || {
        if !note_nav_switch(&b, 3) {
            return;
        }
        b.show_settings_page();
    });

    let b = bridge.clone();
    app.on_about_picked(move || {
        if !note_nav_switch(&b, 3) {
            return;
        }
        b.show_about_page();
    });

    let b = bridge.clone();
    app.on_calendar_picked(move || {
        if !note_nav_switch(&b, 4) {
            return;
        }
        b.show_calendar_page();
    });

    let b = bridge.clone();
    app.on_downloads_picked(move || {
        if !note_nav_switch(&b, 5) {
            return;
        }
        b.show_downloads_page();
    });

    let weak = app.as_weak();
    app.global::<crate::NavState>().on_calendar_picked(move || {
        if let Some(app) = weak.upgrade() {
            app.invoke_navigate_section(4);
        }
    });

    // TV rail: Search is Discover with the on-screen keyboard page open.
    let weak = app.as_weak();
    app.global::<crate::NavState>().on_search_picked(move || {
        if let Some(app) = weak.upgrade() {
            app.invoke_navigate_section(1);
            app.set_discover_tv_search_open(true);
        }
    });

    // TV rail: the profile avatar opens the profile picker.
    let weak = app.as_weak();
    app.global::<crate::NavState>().on_profile_picked(move || {
        if let Some(app) = weak.upgrade() {
            app.invoke_tv_open_profiles();
        }
    });

    let weak = app.as_weak();
    app.global::<crate::NavState>()
        .on_downloads_picked(move || {
            if let Some(app) = weak.upgrade() {
                app.invoke_navigate_section(5);
            }
        });
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Native desktop: in-app playback renders through mpv's OpenGL underlay
    // (src/player.rs). Like the reference prototype, the app runs on the
    // default femtovg GL renderer (it exposes GraphicsAPI::NativeOpenGL to
    // the rendering notifier); skia's presentation path is *not* compatible
    // with drawing mpv into the default framebuffer at BeforeRendering. Set
    // the renderer before the first Slint window is created (which
    // initializes the platform). Never on Android: it uses Slint's
    // android-activity backend, which these overrides would break.
    // SAFETY: configure the process before initializing services or workers.
    #[cfg(not(target_os = "android"))]
    unsafe {
        std::env::set_var("SLINT_BACKEND", "winit");
        std::env::set_var("SLINT_RENDERER", "femtovg");
        // Winit otherwise delegates context menus to Win32/muda, which
        // ignores Slint's dark palette. Use the same rendered popup path
        // as Linux; the Windows UI is compiled with fluent-dark widgets.
        #[cfg(target_os = "windows")]
        std::env::set_var("SLINT_NO_MUDA", "1");
    }

    crate::diagnostics::init();
    // The data dir is known from here on (Android set it in `android_main`).
    last_exit::begin();
    crate::log_file::start();
    crate::startup_trace::begin("app::run");
    let startup_perf = Rc::new(std::cell::RefCell::new(perf::WindowStartup::app_entry()));
    let startup_timer = perf::Timer::new("startup.initialize");
    {
        let _t = startup_trace::section("metadata_transport");
        net::init_metadata_transport();
    }
    // Set the native frame theme before its first creation, avoiding a light
    // title-bar flash. Keep Windows decorations and caption-button behavior.
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .with_winit_window_attributes_hook(|attributes| {
            attributes.with_theme(Some(slint::winit_030::winit::window::Theme::Dark))
        })
        .select()?;
    let app = {
        let _section = perf::Timer::new("startup.create_window");
        let _t = startup_trace::section("create_window");
        AppWindow::new()?
    };
    {
        let _t = startup_trace::section("fonts");
        nova_ui::initialize_fonts(app.window());
    }
    let licenses = startup_trace::section("licenses");
    app.set_app_version(crate::version::DISPLAY.into());
    app.set_update_is_development(!crate::version::is_release());
    about::prepare_license_text(&app);
    app.set_license_sources(
        Rc::new(VecModel::<LicenseSource>::from(
            open_source_license_sources(),
        ))
        .into(),
    );
    drop(licenses);
    // Inspect existence before redb creates the file; an empty old install
    // still deserves the upgrade path rather than being treated as first run.
    let database_existed = app_data_dir()
        .join("nova.redb")
        .try_exists()
        .unwrap_or(true);
    {
        // redb runs a full repair here whenever the previous process did not
        // drop the database (see docs/repository-follow-ons.md).
        let _t = startup_trace::section("storage_open");
        // An AppImage update restart: let the old process release the
        // database first (see `wait_for_previous_instance`).
        #[cfg(all(
            feature = "update-check",
            target_os = "linux",
            not(target_os = "android")
        ))]
        updates::wait_for_previous_instance();
        storage::init_at(&app_data_dir());
    }
    let profiles_section = startup_trace::section("profiles_and_policy");
    profiles::install_record_policy();
    #[cfg(feature = "update-check")]
    let _updates_timer = updates::install(&app);
    let onboarding_visible = onboarding::begin(database_existed);
    let owns_addon_setup = onboarding::owns_addon_setup();
    app.set_onboarding_visible(onboarding_visible);
    sync::migrate_legacy_profiles()?;
    let profile_device = profiles::initialize().map_err(std::io::Error::other)?;
    persistence::register_collections();
    app.set_profiles_remember_last(profile_device.open_last_profile_on_startup);
    let entry_locked_startup = profile_policy::initialize_entry_gate(
        &profiles::ProfileStore::for_profile(&profile_device.active_profile),
    );
    if !profile_device.open_last_profile_on_startup || entry_locked_startup {
        app.set_profiles_require_selection(true);
        app.set_profiles_open(true);
        app.set_show_home(false);
        app.set_more_open(true);
    }
    nova_providers::set_metadata_cache(Arc::new(io::ProviderMetadataCache));
    nova_providers::catalog_grouping::set_catalog_grouping_cache(Arc::new(
        io::CatalogGroupingCache,
    ));
    if !entry_locked_startup {
        if let Err(error) = nova_providers::plugin_settings::configure_plugin_settings(Arc::new(
            plugin_settings::Backend::new(),
        )) {
            io::block_unreadable(plugin_settings::KEY);
            storage::report(storage::Error::new(storage::ErrorKind::Schema, error));
        } else {
            plugin_cache::start_gc_worker();
        }
    }
    drop(profiles_section);
    crate::web_log("nova: window created");

    // Image cache and torrent streaming are always available.
    app.set_show_image_cache(true);
    app.set_show_torrents(true);

    // Discover page structure: on Android the filter header scrolls away
    // with the grid (whole-page scroll — touch devices have no wheel, so
    // drags starting on the filters must scroll too); desktop keeps the
    // header pinned and scrolls only the grid.
    app.set_discover_scroll_page(cfg!(target_os = "android"));

    // Shared stale-response guard for catalog fetches (both targets).
    let catalog_gen = Arc::new(AtomicU64::new(0));

    // In-app player (same window, like the reference prototype): mpv underlay
    // on desktop, HTML5 video element on web. Same public API either way.
    #[cfg(any(feature = "desktop", target_os = "android"))]
    let after_first_frame = Rc::new(std::cell::RefCell::new(None::<Box<dyn FnOnce()>>));
    #[cfg(any(feature = "desktop", target_os = "android"))]
    let first_frame_job = after_first_frame.clone();
    #[cfg(any(feature = "desktop", target_os = "android"))]
    let render_perf = startup_perf.clone();
    // Restore the last volume before libmpv exists so playback never starts
    // louder than the viewer left it.
    #[cfg(not(target_os = "android"))]
    if let Some(volume) = read_json::<f32>(playback_actions::VOLUME_KEY) {
        crate::player::set_startup_volume(volume);
    }
    let player_section = startup_trace::section("player_setup");
    // One pass: mpv's video, then every Slint item over it. Not the buffer
    // swap, which follows AfterRendering.
    #[cfg(any(feature = "desktop", target_os = "android"))]
    let mut render_pass_started = None;
    #[cfg(target_os = "android")]
    let moving = app.as_weak();
    #[cfg(any(feature = "desktop", target_os = "android"))]
    let player = crate::player::Player::setup_with_render_observer(&app, move |state| {
        #[cfg(target_os = "android")]
        if matches!(state, slint::RenderingState::AfterRendering) {
            frame_rate::rendered(&moving);
        }
        if matches!(state, slint::RenderingState::BeforeRendering) {
            render_pass_started = perf::playing().then(std::time::Instant::now);
        }
        if matches!(state, slint::RenderingState::AfterRendering)
            && let Some(started) = render_pass_started.take()
        {
            perf::note_slow("ui.render_pass", started.elapsed());
        }
        if matches!(state, slint::RenderingState::AfterRendering) {
            startup_trace::mark("first_frame_rendered");
            render_perf.borrow_mut().after_render();
        }
        if matches!(state, slint::RenderingState::AfterRendering)
            && let Some(job) = first_frame_job.borrow_mut().take()
        {
            // Leave the rendering notifier before starting workers or touching
            // models: the GL context still belongs to Slint here.
            slint::Timer::single_shot(Duration::ZERO, job);
        }
    });
    #[cfg(not(any(feature = "desktop", target_os = "android")))]
    let player = crate::player::Player::setup(&app);
    #[cfg(feature = "desktop")]
    let desktop_window = desktop_window::DesktopWindow::restore(&app, &player);
    #[cfg(feature = "desktop")]
    {
        let memory = desktop_window.clone();
        let weak = app.as_weak();
        let p = player.clone();
        app.window().on_close_requested(move || {
            if let Some(app) = weak.upgrade() {
                memory.flush(&app, &p);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    drop(player_section);
    let bridge_section = startup_trace::section("bridge_and_services_setup");
    let downloads = DownloadCoordinator::new(app_data_dir().join("downloads"));

    let bridge = Bridge::new(
        app.as_weak(),
        catalog_gen.clone(),
        player.clone(),
        downloads,
    );

    let _poster_intake_owner = poster_intake::RunOwner(bridge.poster_intake.clone());
    bridge.wire_remote_playback();
    bridge.wire_party();
    #[cfg(all(feature = "desktop", any(target_os = "linux", target_os = "windows")))]
    let mut media_controls = media_controls::Service::new(&bridge);
    #[cfg(feature = "desktop")]
    let mut window_chrome = window_chrome::Service::new();
    bridge.wire_completion_prompts();
    backup::install(&app);
    logs::install(&app);
    bridge.setup_viewing_journal();
    bridge.setup_downloads_storage();
    bridge.setup_last_time();
    bridge.setup_watch_queue();
    bridge.setup_smart_offline();
    bridge.setup_release_reminders();
    bridge.setup_bookmarks();
    bridge.setup_local_folders();
    bridge.setup_local_play();
    bridge.setup_sync_inspector();
    bridge.setup_smart_collections();
    bridge.wire_stream_filters();

    bridge
        .last_stream
        .configure_synced(nova_config::app_cache_dir().join("last-stream-v1.json"));
    bridge.shared.lock().unwrap().restoring_models = true;

    // Publish the bridge for the Android camera scanner's JNI entry point
    // (android_qr.rs), which runs off the UI thread.
    crate::app::bridge::install_global_bridge(&bridge);
    drop(bridge_section);
    let wiring_section = startup_trace::section("ui_callback_wiring");

    wiring::wire_profiles(&app, &bridge);
    wiring::wire_addons(&app, &bridge);
    wiring::wire_discover(&app, &bridge);
    wiring::wire_detail(&app, &bridge);
    wiring::wire_accounts(&app, &bridge);
    wiring::wire_library(&app, &bridge);
    wiring::wire_home(&app, &bridge);
    wiring::wire_calendar(&app, &bridge);

    // Application-lifetime debounce, shared with the player's rate controls.
    // Capture first so page destruction and remote UI refresh cannot lose edits.
    let schedule_settings_save = bridge.wire_settings_autosave();
    wiring::wire_storage(&app, &bridge, onboarding_visible);
    wiring::wire_sync(&app, &bridge);
    wiring::wire_categories(&app, &bridge);

    // Startup addon set: the persisted KV list first, plus any
    // extra URLs from NOVA_ADDONS / --addon. Both are installed from their
    // cached manifest when available (no server ping); the cache is only
    // populated by a live fetch the first time an addon is installed.
    drop(wiring_section);
    if !entry_locked_startup {
        let _t = startup_trace::section("addon_packages_init");
        addon_packages::initialize(&bridge);
    }
    let persisted = if entry_locked_startup {
        Vec::new()
    } else {
        read_persisted_addons()
    };
    let mut extra = if entry_locked_startup {
        Vec::new()
    } else {
        configured_addon_urls()
    };
    if !entry_locked_startup && !owns_addon_setup && persisted.is_empty() && extra.is_empty() {
        // First run with no configuration at all: seed with the default.
        extra.push(DEFAULT_ADDON.to_string());
    }

    app.set_empty_hint(SharedString::from(text::tr("Loading configured add-ons…")));
    app.set_searchable_hint(SharedString::from(text::tr("Search")));
    app.set_searchable(true);
    app.set_desktop_decoder_available(cfg!(any(target_os = "windows", target_os = "linux")));
    app.set_hw_plus_available(!cfg!(target_os = "windows"));
    // Touch-driven platform: card menus open as bottom sheets on hold;
    // desktop keeps native right-click popups at the cursor.
    #[cfg(target_os = "android")]
    {
        app.set_touch_menus(true);
        // Android-only settings (e.g. the video decoder) are gated on this.
        app.set_is_android(true);
        // The camera QR scanner is Android-only.
        app.set_sync_qr_scan_available(true);
    }

    if !entry_locked_startup {
        let addons_section = startup_trace::section("addons_install");
        bridge.shared.lock().unwrap().loading_addons = true;
        for addon in &persisted {
            nova_providers::configure_provider_capabilities(
                &addon.url,
                addon.capabilities.unwrap_or_default(),
            );
            bridge.install_persisted(
                &addon.url,
                addon.enabled,
                addon.configure_ok,
                Some(addon.label.clone()),
            );
        }
        for url in &extra {
            bridge.install_persisted(url, true, None, None);
        }
        bridge.shared.lock().unwrap().loading_addons = false;
        bridge.persist_installed();
        addon_packages::reconcile(&bridge);
        drop(addons_section);

        // Restore preferences before deriving Home models: applying Home with
        // temporary defaults would prune the saved poster-rail catalog cache.
        // These settings also control the first artwork decode/encode requests.
        let settings_section = startup_trace::section("settings_restore");
        {
            let mut state = bridge.shared.lock().unwrap();
            state.cache_settings = read_settings();
            state.download_settings = read_download_settings();
            set_active_cache_settings(state.cache_settings.clone());
            bridge.install_applied_settings(&state.cache_settings);
        }
        bridge.settings_to_ui();
        drop(settings_section);

        // Library: restore saved items and render them in the Library page.
        let library_section = startup_trace::section("library_progress_read");
        {
            let mut state = bridge.shared.lock().unwrap();
            state.entries = read_persisted_library();
            // Episode playback history (watched + resume positions).
            state.progress = read_progress_map();
            // Continue Watching removals (local mirror of the synced domain).
            state.continue_hidden = read_continue_hidden();
            // Backfill the sync-era library order for pre-sync saves (their saved
            // order becomes the `added_at_secs` order).
            let _reservation = persistence::reserve(1);
            if _reservation.is_some() && backfill_added_at(&mut state.entries) {
                let entries = state.entries.clone();
                drop(state);
                write_persisted_library(&entries);
            }
        }
        drop(library_section);
        let _t = startup_trace::section("sync_projection_restore");
        bridge.migrate_viewing_activity();
        // Only unapplied records need replay; snapshots already materialized
        // by previous launches/local writes are authoritative and cheap to load.
        bridge.restore_playback_preferences_schema();
        bridge.restore_last_stream_choice();
        if let Err(error) = plugin_settings::restore_retained_settings() {
            storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
        bridge.seed_playback_default_settings();
        bridge.sync_seed();
        bridge.restore_sync_projection();
        bridge.sync_reconcile_progress_aliases();
        bridge.settings_to_ui();
    }
    let services_section = startup_trace::section("profile_services");
    let image_gc_worker = cache_gc::start(&bridge);
    let persistence_worker = persistence::start();
    if !app.get_profiles_require_selection() {
        bridge
            .sessions
            .active()
            .services_requested
            .store(true, Ordering::Release);
        bridge.retry_profile_services();
    }
    bridge.shared.lock().unwrap().restoring_models = false;
    if !entry_locked_startup {
        bridge
            .profile_loaded_epoch
            .store(profiles::active_context().epoch, Ordering::Release);
    }
    bridge.refresh_profiles();
    drop(services_section);
    if profile_device.open_last_profile_on_startup
        && profile_policy::load(&profiles::ProfileStore::for_profile(
            &profile_device.active_profile,
        ))
        .is_ok_and(|p| p.require_pin_on_entry)
    {
        bridge.switch_profile(&profile_device.active_profile);
    }
    if !entry_locked_startup {
        let _t = startup_trace::section("home_and_library_models");
        bridge.apply_library_to_ui();
        // Home landing page: derive Continue Watching, New episodes and Upcoming
        // from viewing activity, playback history and cached episode air dates.
        bridge.rebuild_continue_list();
        bridge.rebuild_upcoming_list();
        bridge.apply_home_to_ui();
        bridge.dispatch_continue_posters();
        bridge.dispatch_upcoming_posters();
        bridge.dispatch_home_catalog_posters();
        // Restore selected featured catalogs from local storage before the first
        // frame, then refresh in the background. Pending manifests do not block
        // cached titles; their completion retries the corresponding live fetch.
        bridge.refresh_home_showcase();
        bridge.refresh_home_catalog_rows();
    }
    // Torrent settings: restore + mirror into the runtime cache read by the
    // engine and the player-close cleanup path.
    {
        let torrent = read_torrent_settings();
        *CURRENT_TORRENT_SETTINGS.lock().unwrap() = torrent;
    }
    bridge.torrent_settings_to_ui();

    #[cfg(all(not(feature = "desktop"), not(target_os = "android")))]
    {
        let sync_settings = nova_sync::read_settings();
        sync_torrent_engine(&active_torrent_settings());
        bridge.downloads.start();
        if sync_settings.enabled {
            bridge.start_sync();
        }
    }
    // Android: like desktop, nothing here is needed to draw Home. The download
    // queue (which may resume work and start the foreground service) and the
    // JobScheduler binder call wait for the first frame with torrent and sync.
    #[cfg(all(target_os = "android", not(feature = "desktop")))]
    {
        let b = bridge.clone();
        *after_first_frame.borrow_mut() = Some(Box::new(move || {
            let _t = startup_trace::section("deferred_services");
            let sync_settings = nova_sync::read_settings();
            crate::app::android_bg::set_periodic_sync(
                sync_settings.enabled && sync_settings.background_enabled,
            );
            b.start_torrent_after_first_frame();
            b.downloads.start();
            if sync_settings.enabled {
                b.start_sync();
            }
            b.preload_viewing_journal();
        }));
    }
    #[cfg(feature = "desktop")]
    {
        let b = bridge.clone();
        *after_first_frame.borrow_mut() = Some(Box::new(move || {
            let _t = startup_trace::section("deferred_services");
            b.start_torrent_after_first_frame();
            b.downloads.start();
            if nova_sync::read_settings().enabled {
                b.start_sync();
            }
            b.preload_viewing_journal();
        }));
    }

    wiring::wire_playback(&app, &bridge);
    wiring::wire_playback_defaults(&app, &bridge, schedule_settings_save);
    wiring::wire_playback_choices(&app, &bridge, &player);
    {
        let _t = startup_trace::section("casting_install");
        bridge.install_casting();
    }

    wiring::wire_osd(&app, &bridge);

    // 250 ms position/buffer state mirror while the player overlay is up, plus episode
    // playback tracking (resume seeks + throttled progress saves + history
    // finalize on close). Both run on the UI thread.
    let _timer = slint::Timer::default();
    let tick_player = player.clone();
    let tick_bridge = bridge.clone();
    let tick_startup_perf = startup_perf.clone();
    #[cfg(feature = "desktop")]
    let tick_window = desktop_window.clone();
    let mut episode_day = today_days();
    let mut episode_inventory_check = std::time::Instant::now();
    let mut last_tick = std::time::Instant::now();
    _timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(250),
        move || {
            // A late tick means something else held the UI thread.
            let late = last_tick
                .elapsed()
                .saturating_sub(Duration::from_millis(250));
            last_tick = std::time::Instant::now();
            perf::note_slow("ui.other_work", late);
            perf::set_playing(tick_bridge.app().is_some_and(|app| {
                app.get_player_open() && app.get_playback_started() && !app.get_is_paused()
            }));
            let _tick = perf::Timer::new("ui.tick");
            let needs_rows = tick_startup_perf.borrow().needs_rows();
            if needs_rows
                && let Some(app) = tick_bridge.app()
                && !app.get_profiles_require_selection()
                && !app.get_onboarding_visible()
                && !app.get_player_open()
            {
                // Polling reports row availability with up to one tick of delay;
                // it does not claim those rows have reached the display.
                let rows = match current_nav(&app) {
                    0 => {
                        app.get_home_continue().row_count()
                            + app.get_home_new_episodes().row_count()
                            + app.get_home_upcoming().row_count()
                            + app.get_home_catalog_cards().row_count()
                    }
                    2 => app.get_library().row_count(),
                    _ => 0,
                };
                tick_startup_perf.borrow_mut().observe_rows(rows);
            }
            {
                let _section = perf::Timer::new("ui.retry_profile_services");
                tick_bridge.retry_profile_services();
            }
            #[cfg(target_os = "android")]
            {
                let _section = perf::Timer::new("ui.poll_reminder_tap");
                release_reminders_android::poll_tap(&tick_bridge);
            }
            #[cfg(target_os = "android")]
            {
                let _section = perf::Timer::new("ui.poll_opened_file");
                own_files::poll_opened(&tick_bridge);
            }
            if let Some(app) = tick_bridge.app() {
                #[cfg(feature = "desktop")]
                {
                    let _section = perf::Timer::new("ui.desktop_window_tick");
                    tick_window.tick(&app, &tick_player);
                }
                app.set_persistence_failed(
                    storage::last_error().is_some() || persistence::failed(),
                );
            }
            {
                let _section = perf::Timer::new("ui.refresh_stremio_surfaces_if_visible");
                tick_bridge.refresh_stremio_surfaces_if_visible();
            }
            let today = today_days();
            if today != episode_day {
                episode_day = today;
                // New/Upcoming move with the day. Prepared on the worker
                // projection (held while a video covers the pages), not
                // rebuilt here: that read every title's episode cache.
                tick_bridge.request_progress_projection();
            }
            if episode_inventory_check.elapsed() >= Duration::from_secs(60) {
                episode_inventory_check = std::time::Instant::now();
                {
                    let _section = perf::Timer::new("ui.refresh_saved_episode_metadata");
                    tick_bridge.refresh_saved_episode_metadata();
                }
                {
                    let _section = perf::Timer::new("ui.reconcile_release_reminders");
                    tick_bridge.reconcile_release_reminders_periodic();
                }
            }
            let was_open = tick_bridge.app().is_some_and(|app| app.get_player_open());
            {
                let _section = perf::Timer::new("ui.refresh_sleep_timer");
                tick_bridge.refresh_sleep_timer();
            }
            {
                let _section = perf::Timer::new("ui.player_tick");
                tick_player.tick();
            }
            // Output-drop evidence belongs in the log the owner can share.
            #[cfg(target_os = "android")]
            for line in tick_player.take_pacing_reports() {
                tracing::info!("{line}");
            }
            tick_bridge.poll_provider_relay();
            {
                let _section = perf::Timer::new("ui.poll_addon_subtitles");
                tick_bridge.poll_addon_subtitles();
            }
            if was_open
                && tick_bridge.app().is_some_and(|app| !app.get_player_open())
                && tick_bridge
                    .shared
                    .lock()
                    .unwrap()
                    .playback_intent
                    .as_ref()
                    .is_some_and(|intent| intent.in_app)
            {
                {
                    let _section = perf::Timer::new("ui.complete_playback_close");
                    tick_bridge.complete_playback_close();
                }
            }
            {
                let _section = perf::Timer::new("ui.remote_tick");
                tick_bridge.remote_tick();
            }
            {
                let _section = perf::Timer::new("ui.party_tick");
                tick_bridge.party_tick();
            }
            {
                let _section = perf::Timer::new("ui.flush_playback_preferences");
                tick_bridge.flush_playback_preferences(false);
            }
            {
                let _section = perf::Timer::new("ui.note_player_progress_from_ui");
                tick_bridge.note_player_progress_from_ui();
            }
            {
                let _section = perf::Timer::new("ui.refresh_playback_tools");
                tick_bridge.refresh_playback_tools();
            }
            {
                let _section = perf::Timer::new("ui.refresh_playback_end_menu");
                tick_bridge.refresh_playback_end_menu();
            }
            {
                let _section = perf::Timer::new("ui.player_stats_tick");
                tick_bridge.player_stats_tick();
            }
            #[cfg(all(feature = "desktop", any(target_os = "linux", target_os = "windows")))]
            {
                let _section = perf::Timer::new("ui.publish_media_controls");
                media_controls.publish(&tick_bridge);
            }
            #[cfg(feature = "desktop")]
            {
                let _section = perf::Timer::new("ui.publish_window_chrome");
                window_chrome.publish(&tick_bridge);
            }
            {
                let _section = perf::Timer::new("ui.refresh_intro_skip");
                tick_bridge.refresh_intro_skip();
            }
            {
                let _section = perf::Timer::new("ui.note_torrent_progress_from_ui");
                tick_bridge.note_torrent_progress_from_ui();
            }
            {
                let _section = perf::Timer::new("ui.refresh_download_rows");
                tick_bridge.refresh_download_rows();
            }
            // Timed apart: together they hid which one took 50 ms.
            {
                let _section = perf::Timer::new("ui.refresh_unified_search_downloads");
                tick_bridge.refresh_unified_search_downloads();
            }
            {
                let _section = perf::Timer::new("ui.calendar_tick");
                tick_bridge.calendar_tick();
            }
            {
                let _section = perf::Timer::new("ui.poster_intake_tick");
                tick_bridge.poster_intake_tick();
            }
            {
                let _section = perf::Timer::new("ui.resume_progress_projection");
                tick_bridge.resume_progress_projection();
                tick_bridge.resume_smart_offline_refresh();
            }
            {
                let _section = perf::Timer::new("ui.smart_offline_tick");
                tick_bridge.smart_offline_tick();
            }
            if tick_bridge
                .app()
                .is_some_and(|app| app.get_show_downloads())
            {
                {
                    let _section = perf::Timer::new("ui.refresh_downloads_page");
                    tick_bridge.refresh_downloads_page();
                }
            }
        },
    );

    let _sync_timer = start_sync_timer(&bridge);
    autoplay_from_env(&bridge);

    crate::web_log("nova: startup complete, entering event loop");
    drop(startup_timer);
    startup_trace::mark("event_loop_entered");
    let result = app.run();
    bridge.flush_pending_settings();
    bridge.close_profile_activations();
    bridge.poster_intake.close();
    #[cfg(all(target_os = "android", not(feature = "desktop")))]
    {
        sync::retire_sync_request(
            &bridge.sync_start_generation,
            bridge.sync_owned_generation.load(Ordering::Acquire),
        );
        bridge.sync_starting.store(false, Ordering::Release);
    }
    bridge.cast_shutdown();
    bridge.cast_wait_shutdown();
    #[cfg(feature = "desktop")]
    desktop_window.flush(&app, &player);
    bridge.persist_outgoing_playback();
    background_json::flush();
    bridge.party_leave_on_exit();
    bridge.shutdown_tracking();
    bridge.shutdown_stremio();
    bridge.shutdown_list_services();
    drop(persistence_worker);
    drop(image_gc_worker);
    result?;
    Ok(())
}

/// Keep the Settings → Sync status line fresh while that subpage is open
/// (background syncs complete on the tokio runtime; this mirrors them).
/// Runs for as long as the returned timer lives.
fn start_sync_timer(bridge: &Bridge) -> slint::Timer {
    let sync_timer = slint::Timer::default();
    let sync_tick_bridge = bridge.clone();
    sync_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(2),
        move || {
            let _tick = perf::Timer::new("sync.tick");
            {
                let _section = perf::Timer::new("sync.replay_sync_projection");
                sync_tick_bridge.replay_sync_projection();
            }
            {
                let _section = perf::Timer::new("sync.addon_packages_reconcile");
                addon_packages::reconcile(&sync_tick_bridge);
            }
            // Android doesn't surface connectivity changes to native code, so
            // poll the active network and hand changes to iroh.
            #[cfg(target_os = "android")]
            if crate::player::network_changed() {
                nova_sync::notify_network_change();
            }
            if sync_tick_bridge
                .app()
                .map(|a| a.get_show_settings())
                .unwrap_or(false)
            {
                {
                    let _section = perf::Timer::new("sync.sync_status_to_ui");
                    sync_tick_bridge.sync_status_to_ui();
                }
            }
        },
    );
    sync_timer
}

/// Testing convenience: set NOVA_AUTOPLAY_URL to auto-open a stream shortly
/// after startup (useful for quick manual/headless checks of the player).
/// Native only.
fn autoplay_from_env(bridge: &Bridge) {
    if let Ok(url) = std::env::var("NOVA_AUTOPLAY_URL") {
        let autoplay_bridge = bridge.clone();
        let autoplay_timer = slint::Timer::default();
        autoplay_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(1500),
            move || {
                eprintln!("[autoplay] opening {url}");
                if !autoplay_bridge.open_player(url.clone()) {
                    eprintln!("[autoplay] playback unavailable");
                }
            },
        );
        std::mem::forget(autoplay_timer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    use slint::platform::{PointerEventButton, WindowEvent};

    fn tap(app: &AppWindow, element: ElementHandle) {
        let position = element.absolute_position();
        let size = element.size();
        let position = slint::LogicalPosition::new(
            position.x + size.width / 2.0,
            position.y + size.height / 2.0,
        );
        for event in [
            WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            },
            WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            },
        ] {
            app.window().dispatch_event(event);
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    }

    fn more_link(app: &AppWindow, label: &str) -> ElementHandle {
        ElementHandle::find_by_accessible_label(app, label)
            .find(|item| item.accessible_role() == Some(AccessibleRole::Button))
            .unwrap_or_else(|| panic!("missing More link {label}"))
    }

    fn assert_one_rail(app: &AppWindow) {
        assert_eq!(
            ElementHandle::find_by_element_type_name(app, "SideNav").count(),
            1,
            "production routing keeps one stationary desktop rail"
        );
        assert_eq!(
            ElementHandle::find_by_element_type_name(app, "BottomNav").count(),
            0
        );
    }

    #[test]
    fn production_navigation_preserves_origin_and_stationary_chrome() {
        // Slint and storage are process globals. Run the real callback wiring
        // in an isolated process with an empty local library and no addons,
        // rather than replacing the Bridge's model refreshes with mock flags.
        const TEST_DIR: &str = "NOVA_PRODUCTION_NAV_TEST_DIR";
        let Some(root) = std::env::var_os(TEST_DIR) else {
            let root = std::env::temp_dir().join(format!(
                "nova-production-nav-test-{}-{}",
                std::process::id(),
                nova_config::now_ms()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(TEST_DIR, &root)
                .args([
                    "--exact",
                    "app::run::tests::production_navigation_preserves_origin_and_stationary_chrome",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            fs::remove_dir_all(root).unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let root = PathBuf::from(root);
        i_slint_backend_testing::init_integration_test_with_mock_time();
        storage::init_at(&root);
        let app = AppWindow::new().unwrap();
        app.global::<crate::Anim>().set_enabled(false);
        let player = crate::player::Player::setup(&app);
        let downloads = DownloadCoordinator::new(root.join("downloads"));
        #[cfg(feature = "desktop")]
        let bridge = {
            // No poster workers consume requests in this empty fixture.
            Bridge::new(
                app.as_weak(),
                Arc::new(AtomicU64::new(0)),
                player,
                downloads,
            )
        };
        #[cfg(not(feature = "desktop"))]
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        );
        assert!(bridge.shared.lock().unwrap().installed.is_empty());
        wire_page_navigation(&app, &bridge);
        app.show().unwrap();

        for width in [700, 1100] {
            app.window().set_size(slint::PhysicalSize::new(width, 800));
            for (index, slot, label, component) in [
                (4, 3, "Calendar", "CalendarPage"),
                (5, 4, "Downloads", "DownloadsPage"),
            ] {
                app.window().set_size(slint::PhysicalSize::new(width, 800));
                app.invoke_navigate_section(3);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
                assert!(app.get_more_open());
                // Mouse rail selection reaches the exact production global
                // NavState callback and must establish a direct Back origin.
                let direct = ElementHandle::find_by_element_type_name(&app, "SideItem")
                    .nth(slot)
                    .unwrap();
                tap(&app, direct);
                assert!(!app.get_more_open(), "{label} must close desktop More");
                assert_eq!(current_nav(&app), index);
                assert_eq!(
                    ElementHandle::find_by_element_type_name(&app, component).count(),
                    1
                );
                assert_one_rail(&app);
                app.set_system_back_request(app.get_system_back_request() + 1);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
                assert!(app.get_show_home(), "direct {label} Back returns Home");
                assert!(!app.get_more_open());

                // Calendar is a More link only on narrow layouts, where
                // Downloads has its own tab; the wide shortcut above
                // deliberately has a direct origin.
                app.window().set_size(slint::PhysicalSize::new(699, 800));
                app.invoke_navigate_section(3);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
                let bar = ElementHandle::find_by_element_type_name(&app, "BottomNav")
                    .next()
                    .unwrap()
                    .absolute_position();
                let from_more = component == "CalendarPage";
                if from_more {
                    tap(&app, more_link(&app, label));
                } else {
                    let tab = ElementHandle::find_by_element_id(&app, "BottomNav::tab_downloads")
                        .next()
                        .unwrap();
                    tap(&app, tab);
                }
                assert_eq!(current_nav(&app), index);
                assert_eq!(
                    ElementHandle::find_by_element_type_name(&app, "SideNav").count(),
                    0
                );
                if !from_more {
                    assert!(!app.get_more_open(), "{label} tab must close More");
                    assert_eq!(
                        ElementHandle::find_by_element_type_name(&app, component).count(),
                        1
                    );
                    app.set_system_back_request(app.get_system_back_request() + 1);
                    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
                    assert!(app.get_show_home(), "{label} tab Back returns Home");
                    assert!(!app.get_more_open());
                    continue;
                }
                app.set_system_back_request(app.get_system_back_request() + 1);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
                assert!(app.get_more_open(), "More-link {label} Back returns More");
                assert!(!app.get_show_home());
                assert_eq!(
                    ElementHandle::find_by_element_type_name(&app, "BottomNav").count(),
                    1
                );
                assert_eq!(
                    ElementHandle::find_by_element_type_name(&app, "BottomNav")
                        .next()
                        .unwrap()
                        .absolute_position(),
                    bar
                );
                assert_eq!(
                    ElementHandle::find_by_element_type_name(&app, component).count(),
                    0
                );
                app.set_system_back_request(app.get_system_back_request() + 1);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
                assert!(app.get_show_home());
                assert!(!app.get_more_open());
            }
        }
        // No startup addon/tracking/download workers were started.
        assert!(bridge.shared.lock().unwrap().installed.is_empty());
        assert!(bridge.downloads.jobs().is_empty());
    }

    #[test]
    fn undo_bar_reverses_library_removal_by_tap_keyboard_and_remote() {
        // Same isolated-process fixture as the navigation test: real Bridge,
        // real storage, the production undo wiring, driven through the UI.
        const TEST_DIR: &str = "NOVA_UNDO_BAR_TEST_DIR";
        let Some(root) = std::env::var_os(TEST_DIR) else {
            let root = std::env::temp_dir().join(format!(
                "nova-undo-bar-test-{}-{}",
                std::process::id(),
                nova_config::now_ms()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(TEST_DIR, &root)
                .args([
                    "--exact",
                    "app::run::tests::undo_bar_reverses_library_removal_by_tap_keyboard_and_remote",
                    "--nocapture",
                ])
                .output()
                .unwrap();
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
        i_slint_backend_testing::init_integration_test_with_mock_time();
        storage::init_at(&root);
        let app = AppWindow::new().unwrap();
        app.global::<crate::Anim>().set_enabled(false);
        let player = crate::player::Player::setup(&app);
        let downloads = DownloadCoordinator::new(root.join("downloads"));
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        );
        wire_page_navigation(&app, &bridge);
        let b = bridge.clone();
        app.on_undo_pressed(move |serial| b.undo_pressed(serial));
        let b = bridge.clone();
        app.on_undo_expired(move |serial| b.undo_expired(serial));

        let entry = |id: &str, name: &str| -> LibraryEntry {
            serde_json::from_value(serde_json::json!({"id": id, "type_": "series", "name": name}))
                .unwrap()
        };
        bridge.shared.lock().unwrap().entries = vec![
            entry("a", "Andor"),
            entry("b", "Bluey"),
            entry("c", "Cosmos"),
        ];
        let order = |bridge: &Bridge| {
            bridge
                .shared
                .lock()
                .unwrap()
                .entries
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        app.window().set_size(slint::PhysicalSize::new(390, 844));
        app.set_show_home(false);
        app.set_show_library(true);
        app.show().unwrap();
        bridge.apply_library_to_ui();
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        let step = |ms: u64| i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
        let remove = |name: &str| {
            let index = app
                .get_library()
                .iter()
                .position(|card| card.title == name)
                .unwrap_or_else(|| panic!("{name} is not in the grid"));
            bridge.remove_library_at(index);
            step(50);
        };

        // 1. Tap Undo.
        remove("Bluey");
        assert_eq!(order(&bridge), ["a", "c"]);
        assert!(app.get_undo_visible());
        assert!(app.get_undo_message().contains("Bluey"));
        let undo = ElementHandle::find_by_accessible_label(&app, "Undo")
            .find(|item| item.accessible_role() == Some(AccessibleRole::Button))
            .expect("the undo bar's Undo button");
        tap(&app, undo);
        step(50);
        assert_eq!(
            order(&bridge),
            ["a", "b", "c"],
            "Undo restores the former position"
        );
        assert!(!app.get_undo_visible());

        // 2. The offer expires: the removal stays and nothing is pending.
        remove("Andor");
        step(4800);
        assert!(
            app.get_undo_visible(),
            "the offer stays for its full window"
        );
        step(400);
        assert!(!app.get_undo_visible(), "the countdown closes the offer");
        assert!(bridge.shared.lock().unwrap().pending_undo.is_none());
        assert_eq!(order(&bridge), ["b", "c"]);

        // 3. Ctrl+Z on a desktop keyboard.
        remove("Cosmos");
        assert_eq!(order(&bridge), ["b"]);
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Control.into(),
        });
        app.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "z".into() });
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "z".into() });
        app.window().dispatch_event(WindowEvent::KeyReleased {
            text: slint::platform::Key::Control.into(),
        });
        step(50);
        assert_eq!(order(&bridge), ["b", "c"], "Ctrl+Z undoes");

        // 4. TV remote: the offer takes focus, Back leaves it, Menu returns,
        // OK undoes.
        app.global::<crate::InterfaceStyle>().set_tv(true);
        step(50);
        remove("Bluey");
        assert!(app.get_undo_focus(), "TV focuses the offer");
        let key = |k: slint::platform::Key| {
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text: k.into() });
            step(30);
        };
        key(slint::platform::Key::Back);
        assert!(!app.get_undo_focus(), "Back returns to the page");
        assert!(
            app.get_undo_visible(),
            "the offer stays until its countdown ends"
        );
        key(slint::platform::Key::Menu);
        assert!(app.get_undo_focus(), "Menu returns to the offer");
        key(slint::platform::Key::Return);
        assert_eq!(order(&bridge), ["b", "c"], "OK undoes on TV");
        assert!(!app.get_undo_visible());
    }

    #[test]
    fn tv_remote_reaches_empty_state_actions() {
        // An empty Library and an empty Home on TV: Right from the rail
        // focuses the empty state's button and OK runs it.
        const TEST_DIR: &str = "NOVA_TV_EMPTY_TEST_DIR";
        let Some(root) = std::env::var_os(TEST_DIR) else {
            let root = std::env::temp_dir().join(format!(
                "nova-tv-empty-test-{}-{}",
                std::process::id(),
                nova_config::now_ms()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(TEST_DIR, &root)
                .args([
                    "--exact",
                    "app::run::tests::tv_remote_reaches_empty_state_actions",
                    "--nocapture",
                ])
                .output()
                .unwrap();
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
        i_slint_backend_testing::init_integration_test_with_mock_time();
        storage::init_at(&root);
        let app = AppWindow::new().unwrap();
        app.global::<crate::Anim>().set_enabled(false);
        app.global::<crate::InterfaceStyle>().set_tv(true);
        let player = crate::player::Player::setup(&app);
        let downloads = DownloadCoordinator::new(root.join("downloads"));
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        );
        wire_page_navigation(&app, &bridge);
        app.window().set_size(slint::PhysicalSize::new(1280, 720));
        app.show().unwrap();
        let step = |ms: u64| i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
        let key = |k: slint::platform::Key| {
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            step(30);
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text: k.into() });
            step(30);
        };
        let empty_button = |label: &str| {
            ElementHandle::find_by_accessible_label(&app, label)
                .find(|item| item.accessible_role() == Some(AccessibleRole::Button))
                .unwrap_or_else(|| panic!("the empty state's {label} button"))
        };

        // Library, nothing saved: Right → Browse Discover, OK opens Discover.
        app.invoke_navigate_section(2);
        bridge.apply_library_to_ui();
        step(100);
        assert_eq!(current_nav(&app), 2);
        let _ = empty_button("Browse Discover");
        key(slint::platform::Key::RightArrow);
        key(slint::platform::Key::Return);
        step(100);
        assert_eq!(
            current_nav(&app),
            1,
            "OK on the Library empty state opens Discover"
        );

        // Home, nothing to show: Right → Browse Discover, Right → Addons,
        // Left back, OK opens Discover.
        app.invoke_navigate_section(0);
        step(100);
        // Production republishes page factories here (page_factories.rs),
        // which ends in this focus recovery.
        app.invoke_focus_mounted_page();
        step(16);
        assert_eq!(current_nav(&app), 0);
        let _ = empty_button("Addons");
        key(slint::platform::Key::RightArrow);
        key(slint::platform::Key::RightArrow);
        key(slint::platform::Key::LeftArrow);
        key(slint::platform::Key::Return);
        step(100);
        assert_eq!(
            current_nav(&app),
            1,
            "OK on the Home empty state opens Discover"
        );

        // Home again, OK on Addons opens Settings → Addons.
        app.invoke_navigate_section(0);
        step(100);
        // Production republishes page factories here (page_factories.rs),
        // which ends in this focus recovery.
        app.invoke_focus_mounted_page();
        step(16);
        key(slint::platform::Key::RightArrow);
        key(slint::platform::Key::RightArrow);
        key(slint::platform::Key::Return);
        step(100);
        assert!(app.get_show_settings(), "OK on Addons opens Settings");
    }
}
