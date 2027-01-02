//! What the window's callbacks do, one function per area. `run` calls them in
//! the order written here; most only forward to the [`Bridge`].
use super::*;
use nova_playback_api::PlaybackAction;

/// Profiles, PINs and their policies.
pub(super) fn wire_profiles(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_management_backgrounded(move || b.suspend_profile_management());
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_policy_search_titles(move || b.policy_search_titles());
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_policy_finish_title_search(move || b.policy_finish_title_search());
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_policy_allow_selected_title(move || b.policy_allow_selected_title());
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_pin_input_edit(move |digit| {
            if let Some(app) = b.app() {
                let ui = app.global::<crate::MoreBridge>();
                let mut value = ui.get_pin_input().to_string();
                if digit == -1 {
                    value.clear();
                } else if digit == -2 {
                    value.pop();
                } else if (0..=9).contains(&digit) && value.len() < 8 {
                    value.push(char::from(b'0' + digit as u8));
                }
                ui.set_pin_length(value.len() as i32);
                ui.set_pin_input(value.into());
            }
        });
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_pin_submit(move |pin| b.submit_profile_pin(pin.as_str()));
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_pin_cancel(move || b.cancel_profile_pin());
    let b = bridge.clone();
    app.global::<crate::MoreBridge>().on_policy_edit(move |id| {
        if profiles::valid_id(id.as_str()) {
            b.edit_profile_policy(id.as_str());
        }
    });
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_policy_title_toggle(move |key| b.toggle_profile_policy_title(key.as_str()));
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_policy_addon_toggle(move |owner| b.toggle_profile_policy_addon(owner.as_str()));
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_policy_save(move || b.save_profile_policy_editor());
    let b = bridge.clone();
    app.global::<crate::MoreBridge>()
        .on_management_closed(move || b.close_profile_management());
    let b = bridge.clone();
    app.on_profile_create(move |name| b.create_profile(name.as_str()));
    let b = bridge.clone();
    app.on_profile_rename(move |id, name| b.rename_profile(id.as_str(), name.as_str()));
    let b = bridge.clone();
    app.on_profile_switch(move |id| b.switch_profile(id.as_str()));
    let b = bridge.clone();
    app.on_profile_delete(move |id| b.delete_profile(id.as_str()));
    let b = bridge.clone();
    app.on_profile_remember_last_changed(move |enabled| b.remember_profile_on_startup(enabled));
}

/// Installing, ordering and configuring addons.
pub(super) fn wire_addons(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_addon_added(move |url| b.add_addon(&url));
    let b = bridge.clone();
    app.on_addon_browser_load(move |force| b.load_addon_browser(force));
    let b = bridge.clone();
    app.on_addon_browser_filter_changed(move || b.apply_addon_browser_rows());
    let b = bridge.clone();
    app.on_addon_browser_action(move |url| b.addon_browser_action(&url));
    let b = bridge.clone();
    app.on_addon_browser_source_open(move || b.open_addon_browser_source());
    app.on_addon_zip_import_requested(super::addon_picker::pick_zip);

    let b = bridge.clone();
    app.on_addon_toggled(move |i| {
        if let Some(idx) = b.installed_row_index(i as usize) {
            b.toggle_addon(idx);
        }
    });

    let b = bridge.clone();
    app.on_addon_remove(move |i| {
        if let Some(idx) = b.installed_row_index(i as usize) {
            b.remove_addon_at(idx);
        }
    });

    let b = bridge.clone();
    app.on_addon_move_up(move |i| {
        if let Some(idx) = b.installed_row_index(i as usize) {
            b.move_addon(idx, -1);
        }
    });

    let b = bridge.clone();
    app.on_addon_move_down(move |i| {
        if let Some(idx) = b.installed_row_index(i as usize) {
            b.move_addon(idx, 1);
        }
    });

    let b = bridge.clone();
    app.on_addon_refresh(move |i| {
        if let Some(idx) = b.installed_row_index(i as usize) {
            b.refresh_addon(idx);
        }
    });

    let b = bridge.clone();
    app.on_addon_filter_changed(move || b.apply_addon_rows());

    // Settings → Addons → "Copy link": the install URL stays out of the row
    // (it used to be the row's description) and is copied from here instead.
    // Clipboard writes are best effort, so nothing is reported back to the UI.
    let b = bridge.clone();
    app.on_addon_copy_link(move |url| b.addon_copy_link(&url));

    // Open the addon's web configuration page in the system browser: the
    // desktop's default browser (`xdg-open`) or, on Android, an `ACTION_VIEW`
    // link intent without a MIME type (an explicit video MIME — what the
    // stream fallback uses — would exclude the browser).
    let b = bridge.clone();
    app.on_addon_capabilities_changed(move |url, streams, metadata| {
        b.apply_provider_capabilities(
            &url,
            nova_providers::ProviderCapabilities { streams, metadata },
            true,
        );
    });
    let b = bridge.clone();
    app.on_plugin_setting_changed({
        let b = bridge.clone();
        move |url, key, value| {
            b.change_plugin_setting(&url, &key, &value);
        }
    });
    app.on_plugin_settings_clear({
        let b = bridge.clone();
        move |url| {
            b.clear_plugin_settings(&url, false);
        }
    });
    app.on_plugin_cache_clear({
        let b = bridge.clone();
        move |url| {
            b.clear_plugin_settings(&url, true);
        }
    });
    app.on_addon_configure(move |url| {
        if nova_providers::supports_provider_configuration(&url) {
            let config = nova_providers::provider_capabilities(&url).unwrap_or_default();
            if let Some(app) = b.app() {
                let label = b
                    .shared
                    .lock()
                    .unwrap()
                    .installed
                    .iter()
                    .find(|a| a.url == url.as_str())
                    .map(|a| a.label.clone())
                    .unwrap_or_default();
                app.set_addon_config_capabilities(nova_providers::supports_capability_config(&url));
                app.set_plugin_settings_notice("".into());
                b.refresh_plugin_settings_ui(&url);
                app.set_addon_config_label(label.into());
                app.set_addon_config_url(url);
                app.set_addon_config_streams(config.streams);
                app.set_addon_config_metadata(config.metadata);
                app.set_addon_config_open(true);
            }
            return;
        }
        if let Err(e) = crate::player::open_browser(&url) {
            eprintln!("nova: could not open the addon configuration page {url}: {e}");
        }
    });

    app.on_license_source_requested(move |url| {
        if !url.starts_with("https://") {
            eprintln!("nova: refusing non-HTTPS license source URL");
            return;
        }
        if let Err(e) = crate::player::open_browser(&url) {
            eprintln!("nova: could not open license source page {url}: {e}");
        }
    });
}

/// Browsing catalogues and searching.
pub(super) fn wire_discover(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_addon_picked(move |label| b.pick_addon(&label));

    let b = bridge.clone();
    app.on_type_picked(move |label| b.pick_type(&label));

    let b = bridge.clone();
    app.on_catalog_picked(move |label| b.pick_catalog(&label));

    let b = bridge.clone();
    app.on_genre_picked(move |label| b.pick_genre(&label));

    let b = bridge.clone();
    app.on_search_activated(move || b.activate_search_filters());

    let b = bridge.clone();
    app.on_search_scope_picked(move |scope| b.pick_search_scope(scope));

    let b = bridge.clone();
    app.on_home_search_picked(move || {
        if !note_nav_switch(&b, 1) {
            return;
        }
        b.show_discover_page();
        b.activate_search_filters();
        if let Some(app) = b.app() {
            app.set_discover_search_focused(true);
            app.set_discover_kb_zone(2);
            app.set_discover_kb_ctl(3);
            app.global::<crate::DiscoverBridge>().invoke_focus_shell();
        }
    });

    let b = bridge.clone();
    app.on_search_filter_picked(move |kind, index| b.pick_search_filter(kind, index));

    let b = bridge.clone();
    app.on_search_edited(move |text| b.search_edited(&text));

    let b = bridge.clone();
    app.on_search_submitted(move |text| b.submit_search(&text));

    let b = bridge.clone();
    app.on_search_back_picked(move || b.close_search_results());
    bridge.load_search_history();
    let b = bridge.clone();
    app.on_search_history_cleared(move || b.clear_search_history());
    let b = bridge.clone();
    app.on_search_history_selected(move |index| b.replay_search_history(index));
    let b = bridge.clone();
    app.on_search_history_item_removed_at(move |index| b.remove_search_history_item_at(index));
    let b = bridge.clone();
    app.on_search_history_item_removed(move |query| b.remove_search_history_item(&query));

    let b = bridge.clone();
    app.on_item_selected(move |_id, idx| b.item_selected(idx as usize));

    let b = bridge.clone();
    app.on_load_more(move || b.load_more());

    // Poster unloading for endless-scroll sessions (Discover / Library).
    let b = bridge.clone();
    app.on_visible_range(move |f, l| b.visible_range(false, f, l));

    let b = bridge.clone();
    app.on_library_visible_range(move |f, l| b.visible_range(true, f, l));
}

/// The title page: streams, episodes and extras.
pub(super) fn wire_detail(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_stream_picked(move |idx| b.stream_picked(idx as usize));
    let b = bridge.clone();
    app.on_stream_page_picked(move |page| b.stream_page_picked(page as usize));

    let b = bridge.clone();
    app.on_stream_action_requested(move |id| b.open_stream_action(id.as_ref()));

    let b = bridge.clone();
    app.on_stream_action_selected(move |id, action| b.stream_action_selected(id.as_ref(), action));

    let b = bridge.clone();
    app.on_stream_filter_picked(move |idx| b.stream_filter_picked(idx as usize));

    let b = bridge.clone();
    app.on_stream_refresh_requested(move || b.refresh_stream_sources());

    let b = bridge.clone();
    app.on_stream_selector_back(move || b.stream_selector_back());

    let b = bridge.clone();
    app.on_season_picked(move |idx| b.season_picked(idx as usize));
    let b = bridge.clone();
    app.on_catalog_grouping_detail_all_seasons(move || b.catalog_detail_all_seasons());
    let b = bridge.clone();
    app.on_season_download_start(move |idx, unwatched| {
        b.season_download_start(idx as usize, unwatched)
    });
    let b = bridge.clone();
    app.on_season_download_confirm(move || b.season_download_confirm());
    let b = bridge.clone();
    app.on_season_download_retry(move || b.season_download_retry());
    let b = bridge.clone();
    app.on_season_download_cancel(move || b.stream_selector_back());

    let b = bridge.clone();
    app.on_episode_picked(move |idx| b.episode_picked(idx as usize));

    let b = bridge.clone();
    app.on_episode_page_picked(move |p| b.episode_page_picked(p));

    let b = bridge.clone();
    app.on_episode_toggle_watched(move |idx| b.episode_toggle_watched(idx as usize));

    let b = bridge.clone();
    app.on_episode_watch_action(move |idx, a| b.episode_watch_action(idx as usize, a));
    let b = bridge.clone();
    app.on_progress_scope_changed(move |index| b.change_progress_scope(index));

    let b = bridge.clone();
    app.on_season_watch_action(move |idx, a| b.season_watch_action(idx as usize, a));

    let b = bridge.clone();
    app.on_episodes_back(move || b.episodes_back());

    let b = bridge.clone();
    app.on_detail_tab_picked(move |t| b.detail_tab_picked(t));

    let b = bridge.clone();
    app.on_episode_filter_changed(move |t| b.episode_filter_changed(t));

    let b = bridge.clone();
    app.on_watch_now(move || b.watch_now());

    let b = bridge.clone();
    app.on_detail_extra_picked(move |kind, target| b.detail_extra_picked(kind, &target));
}

/// Trackers, list services and Stremio.
pub(super) fn wire_accounts(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_tracking_connect(move |a0, a1, a2| {
        b.tracking_connect(a0, a1.to_string(), a2.to_string())
    });
    let b = bridge.clone();
    app.on_tracking_complete(move |a0, a1| b.tracking_complete(a0, a1.to_string()));
    let b = bridge.clone();
    app.on_tracking_disconnect(move |a0| b.tracking_disconnect(a0));
    let b = bridge.clone();
    app.on_tracking_cancel(move |a0| b.tracking_cancel(a0));
    let b = bridge.clone();
    app.on_tracking_reset(move || b.tracking_reset());
    let b = bridge.clone();
    app.on_stremio_connect(move || b.stremio_connect());
    let b = bridge.clone();
    app.on_list_services_connect(move |a0, a1, a2| {
        b.list_services_connect(a0, a1.into(), a2.into())
    });
    let b = bridge.clone();
    app.on_list_services_disconnect(move |a0| b.list_services_disconnect(a0));
    let b = bridge.clone();
    app.on_list_services_cancel(move |a0| b.list_services_cancel(a0));
    let b = bridge.clone();
    app.on_list_services_sync(move |a0| b.list_services_sync(a0));
    let b = bridge.clone();
    app.on_list_services_automatic_changed(move |a0, a1| b.list_services_automatic_changed(a0, a1));
    let b = bridge.clone();
    app.on_list_services_scope_changed(move |a0, a1| b.list_services_scope_changed(a0, a1));
    let b = bridge.clone();
    app.on_list_services_open_account(move |a0| b.list_services_open_account(a0));
    let b = bridge.clone();
    app.on_list_services_title_open(move |a0| b.list_services_title_open(a0));
    let b = bridge.clone();
    app.on_list_services_title_select(move |a0, a1, a2| b.list_services_title_select(a0, a1, a2));
    let b = bridge.clone();
    app.on_list_services_title_sync(move |a0| b.list_services_title_sync(a0));
    let b = bridge.clone();
    app.on_stremio_cancel(move || b.stremio_cancel());
    let b = bridge.clone();
    app.on_stremio_start(move || b.stremio_start());
    let b = bridge.clone();
    app.on_stremio_sync(move || b.stremio_sync());
    let b = bridge.clone();
    app.on_stremio_automatic_changed(move |enabled| b.stremio_automatic(enabled));
    let b = bridge.clone();
    app.on_stremio_mode_changed(move |index| b.stremio_mode(index));
    let b = bridge.clone();
    app.on_stremio_title_search(move |query| b.stremio_title_search(query.to_string()));
    let b = bridge.clone();
    app.on_stremio_title_pick(move |index| b.stremio_title_pick(index));
    let b = bridge.clone();
    app.on_stremio_title_assign(move |row, target| b.stremio_title_assign(row, target));
    let b = bridge.clone();
    app.on_stremio_title_confirm(move |history| b.stremio_title_confirm(history));
    let b = bridge.clone();
    app.on_stremio_title_unlink(move || b.stremio_title_unlink());
    let b = bridge.clone();
    app.on_stremio_disconnect(move || b.stremio_disconnect());
    let b = bridge.clone();
    app.on_stremio_open_link(move || b.stremio_open_link());
    let b = bridge.clone();
    app.on_tracking_automatic(move |service, enabled| b.tracking_automatic(service, enabled));
    let b = bridge.clone();
    app.on_tracking_show(move || b.tracking_show());
    let b = bridge.clone();
    app.on_tracking_close(move || b.tracking_close());
    let b = bridge.clone();
    app.on_tracking_search(move |a0, a1| b.tracking_search(a0, a1.to_string()));
    let b = bridge.clone();
    app.on_tracking_pick(move |a0| b.tracking_pick(a0));
    let b = bridge.clone();
    app.on_tracking_preview(move |a0, a1, a2| {
        b.tracking_preview(a0.to_string(), a1.to_string(), a2.to_string())
    });
    let b = bridge.clone();
    app.on_tracking_confirm(move || b.tracking_confirm());
    let b = bridge.clone();
    app.on_tracking_accept_setup(move |revision, history| {
        b.tracking_accept_setup(revision.to_string(), history)
    });
    let b = bridge.clone();
    app.on_tracking_adjust_setup(move |index| b.tracking_adjust_setup(index));
    let b = bridge.clone();
    app.on_tracking_cancel_adjust(move || b.tracking_cancel_adjust());
    let b = bridge.clone();
    app.on_tracking_assign(move |row, value| b.tracking_assign(row, value.to_string()));
    let b = bridge.clone();
    app.on_tracking_edit(move |a0, a1, a2, a3, a4, a5, a6, a7| {
        b.tracking_edit(
            a0.to_string(),
            a1.to_string(),
            a2,
            a3.to_string(),
            a4,
            a5.to_string(),
            a6,
            a7.to_string(),
        )
    });
    let b = bridge.clone();
    app.on_tracking_action(move |a0, a1| b.tracking_action(a0.to_string(), a1));
}

/// The library, and leaving a title.
pub(super) fn wire_library(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_modal_closed(move || b.modal_closed());
    let b = bridge.clone();
    app.on_related_detail_back(move || b.related_detail_back());

    // Library callbacks.
    let b = bridge.clone();
    // The backend emits save feedback only after accepting the addition;
    // duplicate warnings may delay or cancel this request.
    app.on_add_to_library(move || b.toggle_current_in_library());
    let b = bridge.clone();
    app.on_library_duplicate_action(move |index| b.library_duplicate_action(index));

    let b = bridge.clone();
    app.on_detail_library_action(move |action| b.detail_library_action(action));

    let b = bridge.clone();
    app.on_detail_library_status_code(move || b.detail_library_status_code());

    let b = bridge.clone();
    app.on_remove_library_item(move |i| b.remove_library_at(i as usize));
    library_select::setup_library_selection(app, bridge);
    pick::setup_pick(app, bridge);

    let b = bridge.clone();
    app.on_library_item_picked(move |i| b.open_library_item(i as usize));
}

/// Home: navigation, the showcase and its rows.
pub(super) fn wire_home(app: &AppWindow, bridge: &Bridge) {
    // Route callbacks share the same production wiring used by headless tests.
    wire_page_navigation(app, bridge);
    crate::diagnostics::watch_connectivity(app.as_weak());
    catalog_grouping::wire_catalog_grouping_callbacks(app, bridge);

    tv_hero::wire_tv_hero(app, bridge);

    let b = bridge.clone();
    app.on_home_featured_picked(move || b.home_showcase_picked());

    let b = bridge.clone();
    app.on_home_featured_watch_now(move || b.home_showcase_watch_now());

    let b = bridge.clone();
    app.on_home_featured_step(move |d| b.home_showcase_step(d));

    let b = bridge.clone();
    app.global::<crate::HomeBridge>()
        .on_featured_peek(move || b.home_showcase_peek());

    // TV Home: the hero's "+" and the card sheet's Add to Library.
    let b = bridge.clone();
    app.global::<crate::HomeBridge>()
        .on_add_to_library(move |kind, index| b.home_add_to_library(kind, index));

    let b = bridge.clone();
    app.on_continue_picked(move |i| b.continue_picked(i as usize));

    let b = bridge.clone();
    app.on_home_history_action(move |type_, id, action| {
        b.watch_history_action(&type_, &id, action)
    });

    let b = bridge.clone();
    app.on_home_episode_action(move |new_row, type_, id, episode, action| {
        b.home_episode_action(new_row, &type_, &id, &episode, action)
    });

    let b = bridge.clone();
    app.on_continue_remove(move |i| b.continue_remove(i as usize));

    let b = bridge.clone();
    app.on_undo_pressed(move |serial| b.undo_pressed(serial));

    let b = bridge.clone();
    app.on_undo_expired(move |serial| b.undo_expired(serial));

    let b = bridge.clone();
    app.on_continue_enter(move |i| b.continue_enter(i as usize));

    let b = bridge.clone();
    app.on_upcoming_picked(move |i| b.upcoming_picked(i as usize));

    let b = bridge.clone();
    app.on_home_catalog_card_picked(move |i| b.home_catalog_card_picked(i as usize));

    // Home's Upcoming shortcut enters the same full planner as the navbar.
    let b = bridge.clone();
    app.on_upcoming_cal_open(move || {
        if !note_nav_switch(&b, 4) {
            return;
        }
        b.show_calendar_page();
    });

    let b = bridge.clone();
    app.on_upcoming_cal_close(move || b.upcoming_cal_close());

    let b = bridge.clone();
    app.on_upcoming_cal_month(move |d| b.upcoming_cal_month(d));

    let b = bridge.clone();
    app.on_upcoming_cal_pick(move |e| b.upcoming_cal_pick(e));

    let b = bridge.clone();
    app.on_upcoming_cal_activate(move || b.upcoming_cal_activate());

    let b = bridge.clone();
    app.on_library_watch_action(move |i, a| b.library_watch_action(i as usize, a));

    let b = bridge.clone();
    app.on_library_status_action(move |i, s| b.library_status_action(i as usize, s));

    let b = bridge.clone();
    app.on_library_status_code(move |i| {
        usize::try_from(i).map_or(-1, |i| b.library_status_code(i))
    });
}

/// The calendar and the downloads page.
pub(super) fn wire_calendar(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_calendar_changed(move || b.calendar_reset());
    let b = bridge.clone();
    app.on_calendar_agenda_more(move |d| b.calendar_agenda_more(d));
    let b = bridge.clone();
    app.on_calendar_artwork_visible(move |key, retained| {
        b.calendar_artwork_visible(key.as_str(), retained)
    });
    let b = bridge.clone();
    app.on_calendar_artwork_active_changed(move |active| b.calendar_artwork_active(active));
    let b = bridge.clone();
    app.on_downloads_page_artwork_visible(move |key, retained| {
        b.downloads_artwork_visible(key.as_str(), retained)
    });
    let b = bridge.clone();
    app.on_downloads_page_artwork_active_changed(move |active| b.downloads_artwork_active(active));

    let b = bridge.clone();
    app.on_calendar_step(move |d| b.calendar_step(d));
    let b = bridge.clone();
    app.on_calendar_today(move || b.calendar_today());
    let b = bridge.clone();
    app.on_calendar_pick(move |d| b.calendar_pick(d));
    let b = bridge.clone();
    app.on_calendar_release_picked(move |k| b.calendar_release_picked(k));
    let b = bridge.clone();
    app.on_downloads_page_query_changed(move |q| b.downloads_page_query_changed(&q));
    let b = bridge.clone();
    app.on_downloads_page_filter_changed(move |f| b.downloads_page_filter_changed(f));
    let b = bridge.clone();
    app.on_downloads_page_sort_changed(move |r| b.downloads_page_sort_changed(r));
    let b = bridge.clone();
    app.on_downloads_page_group_toggled(move |k| b.downloads_page_group_toggled(&k));
    let b = bridge.clone();
    app.on_downloads_page_action(move |k, a| b.downloads_page_action(&k, a));

    // System back on the root screen (HomePage `exit_to_background`). Only
    // Android synthesizes `Key.Back`; elsewhere this callback is unreachable
    // and stays a no-op. Backgrounding (not finishing) keeps the process —
    // sync engine and UI state — alive for the return.
    app.on_exit_to_background(|| {
        #[cfg(target_os = "android")]
        crate::player::move_task_to_back();
    });
}

/// Onboarding, image cache, torrents and downloads.
pub(super) fn wire_storage(app: &AppWindow, bridge: &Bridge, onboarding_visible: bool) {
    let b = bridge.clone();
    app.on_onboarding_addon_added(move |url| b.add_addon(&url));
    let b = bridge.clone();
    app.on_onboarding_finished(move || b.finish_onboarding());
    // Onboarding's "Pair with it" and its poster collage (src/app/onboarding.rs).
    let b = bridge.clone();
    app.global::<crate::OnboardingBridge>()
        .on_pair_device(move || b.onboarding_pair_device());
    if onboarding_visible {
        let b = bridge.clone();
        // After the first frame: the collage is decoration.
        let _ = profiles::invoke_from_event_loop(move || b.load_onboarding_collage());
    }

    let b = bridge.clone();
    app.on_clear_cache(move || b.clear_image_cache());

    let b = bridge.clone();
    app.on_reencode_cache(move || b.reencode_now());
    app.on_cancel_reencode(settings::cancel_cache_rewrite);
    app.on_settings_search_matches(|query, haystack| {
        nova_ui::settings_search_matches(&query, &haystack)
    });

    // Torrent settings callbacks.
    let b = bridge.clone();
    app.on_torrents_changed(move || {
        let Some(app) = b.app() else { return };
        b.update_torrent_settings(|s| {
            s.enabled = app.get_torrent_enabled();
            s.max_mb = app.get_torrent_max_mb().max(0.0).round() as u64;
            s.down_limit_kbps = app.get_torrent_down_limit().max(0.0).round() as u32;
            s.no_cache = app.get_torrent_no_cache();
            s.ram_buffer_mb = app.get_torrent_ram_buffer_mb().max(0.0).round() as u64;
        });
    });

    let b = bridge.clone();
    app.on_torrent_dir_edited(move |dir| {
        let dir = dir.to_string();
        b.update_torrent_settings(|s| s.dir = dir);
    });

    let b = bridge.clone();
    app.on_download_auto_delete_watched_changed(move |enabled| {
        b.set_download_auto_delete_watched(enabled);
    });

    let b = bridge.clone();
    app.on_download_list_remove(move |id| {
        b.remove_download(id.as_str());
    });

    let b = bridge.clone();
    app.on_clear_torrent_cache(move || {
        // Deleting every cached torrent waits for running torrent work and
        // removes whole directories; keep it off the UI thread.
        let b = b.clone();
        let _ = std::thread::Builder::new()
            .name("torrent-clear".into())
            .spawn(move || {
                if let Some(engine) = crate::torrent::engine() {
                    engine.clear_cache();
                }
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    b.refresh_torrent_disk_usage();
                });
            });
    });
}

/// Settings → Sync.
pub(super) fn wire_sync(app: &AppWindow, bridge: &Bridge) {
    // Cross-device sync callbacks (Settings → Sync).
    let b = bridge.clone();
    app.on_sync_changed(move || {
        let Some(app) = b.app() else { return };
        b.sync_set_enabled(app.get_sync_enabled());
    });

    let b = bridge.clone();
    app.on_sync_add_peer(move |id| b.sync_add_peer(&id));

    let b = bridge.clone();
    app.on_sync_remove_peer(move |id| b.sync_remove_peer(&id));

    let b = bridge.clone();
    app.on_sync_now(move || b.sync_now());

    let b = bridge.clone();
    app.on_sync_copy_identity(move || b.sync_copy_identity());

    let b = bridge.clone();
    app.on_sync_device_name_edited(move |name| b.sync_device_name_edited(&name));

    let b = bridge.clone();
    app.on_sync_pair_confirm_changed(move |value| b.sync_pair_confirm_changed(value));

    let b = bridge.clone();
    app.on_sync_local_discovery_changed(move |value| b.sync_local_discovery_changed(value));

    let b = bridge.clone();
    app.on_sync_interval_picked(move |index| b.sync_interval_picked(index));

    let b = bridge.clone();
    app.on_sync_background_changed(move |enabled| b.sync_background_changed(enabled));

    let b = bridge.clone();
    app.on_sync_create_invite(move || b.sync_create_invite());

    let b = bridge.clone();
    app.on_sync_cancel_invite(move |id| b.sync_cancel_invite(&id));

    let b = bridge.clone();
    app.on_sync_copy_ticket(move |ticket| b.sync_copy_ticket(&ticket));

    let b = bridge.clone();
    app.on_sync_join_invite(move |ticket| b.sync_join_invite(&ticket));

    let b = bridge.clone();
    app.on_sync_scan_qr(move || b.sync_scan_qr());

    let b = bridge.clone();
    app.on_sync_respond_pair(move |id, accept| b.sync_respond_pair(&id, accept));
}

/// New episodes, categories, Home's catalogues and library filters.
pub(super) fn wire_categories(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_new_episode_picked(move |i| b.new_episode_picked(i as usize));
    let b = bridge.clone();
    app.on_new_episode_enter(move |i| b.new_episode_enter(i as usize));
    let b = bridge.clone();
    app.on_new_episode_remove(move |i| b.new_episode_remove(i as usize));

    // Category callbacks.
    let b = bridge.clone();
    app.on_category_added(move |name| b.add_category_to_ui(&name));

    let b = bridge.clone();
    app.on_category_removed(move |i| b.remove_category_from_ui(i as usize));
    let b = bridge.clone();
    app.on_category_status_toggled(move |i| b.toggle_category_status(i as usize));

    let b = bridge.clone();
    app.on_home_catalog_add_requested(move || b.home_catalog_add_requested());

    let b = bridge.clone();
    app.on_home_row_catalog_add_requested(move || b.home_row_catalog_add_requested());

    let b = bridge.clone();
    app.on_home_catalog_candidate_picked(move |i| b.home_catalog_candidate_picked(i));

    let b = bridge.clone();
    app.on_home_catalog_added(move |catalog, genre| b.home_catalog_added(catalog, genre));

    let b = bridge.clone();
    app.on_home_catalog_removed(move |i| b.home_catalog_removed(i as usize));

    let b = bridge.clone();
    app.on_home_row_catalog_removed(move |i| b.home_row_catalog_removed(i as usize));

    let b = bridge.clone();
    app.on_home_row_catalog_action(move |i, action| b.home_row_catalog_action(i as usize, action));

    let b = bridge.clone();
    app.on_toggle_entry_category(move |name| b.toggle_entry_category(&name));

    let b = bridge.clone();
    app.on_library_filter_picked(move |cat| b.filter_library(&cat));

    let b = bridge.clone();
    app.on_library_facet_toggled(move |section, key| b.toggle_library_facet(section, &key));

    let b = bridge.clone();
    app.on_library_facets_cleared(move || b.clear_library_facets());

    let b = bridge.clone();
    app.on_library_view_changed(move || b.library_view_changed());
}

/// Local and remote commands share the receiver's behavior and cleanup.
pub(super) fn wire_playback(app: &AppWindow, bridge: &Bridge) {
    let b = bridge.clone();
    app.on_stats_visibility_changed(move |visible| b.stats_visibility_changed(visible));
    let b = bridge.clone();
    app.on_stats_copy(move || b.copy_player_stats());
    let b = bridge.clone();
    app.on_toggle_pause(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::TogglePause);
    });
    let b = bridge.clone();
    app.on_seek(move |position| {
        let _ = b.dispatch_playback_action(PlaybackAction::SeekAbsolute(position as f64));
    });
    let b = bridge.clone();
    app.on_seek_chapter(move |position| {
        let id = format!("c{:016x}", f64::from(position).to_bits());
        let _ = b.dispatch_playback_action(PlaybackAction::SeekChapter { id });
    });
    let b = bridge.clone();
    app.on_seek_scene_bookmark(move |id| {
        let _ = b.dispatch_playback_action(PlaybackAction::SeekBookmark { id: id.to_string() });
    });
    let b = bridge.clone();
    app.on_seek_relative(move |delta| {
        let _ = b.dispatch_playback_action(PlaybackAction::SeekRelative(delta as f64));
    });
    let b = bridge.clone();
    app.on_close_player(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::Stop);
    });
    let b = bridge.clone();
    app.on_intro_skip_mode_changed(move |index| {
        let _ = b.dispatch_playback_action(PlaybackAction::SetIntroSkipMode(index));
    });
    let b = bridge.clone();
    app.on_skip_segment(move || {
        if let Some(token) = b.intro_skip_offer_token() {
            let _ = b.dispatch_playback_action(PlaybackAction::SkipSegment { token });
        }
    });
    let b = bridge.clone();
    app.on_dismiss_skip_segment(move || {
        if let Some(token) = b.intro_skip_offer_token() {
            let _ = b.dispatch_playback_action(PlaybackAction::DismissSkipSegment { token });
        }
    });
    let b = bridge.clone();
    app.on_next_episode_streams(move |token| {
        let _ = b.dispatch_playback_action(PlaybackAction::NextEpisode {
            token: token.to_string(),
        });
    });
    let b = bridge.clone();
    app.on_next_episode_dismiss(move |token| {
        let _ = b.dispatch_playback_action(PlaybackAction::DismissNextEpisode {
            token: token.to_string(),
        });
    });
    let b = bridge.clone();
    app.on_playback_end_stay(move || b.playback_end_stay());
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_sleep_timer_changed(move |mode, value| b.sleep_timer_ui(mode, value));
    // Player More menu (phone/desktop top bar; TV gear group).
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_choose_title_streams(move || b.player_choose_streams());
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_show_title_info(move || b.player_open_title(false));
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_show_title_episodes(move || b.player_open_title(true));
    let b = bridge.clone();
    app.on_playback_end_next(move || b.playback_end_next());
    let b = bridge.clone();
    app.on_auto_next_play(move || b.play_automatic_next());
    let b = bridge.clone();
    app.on_playback_end_details(move || b.playback_end_details());
    let b = bridge.clone();
    app.on_resume_choice(move |resume| {
        let _ = b.dispatch_playback_action(PlaybackAction::Resume(resume));
    });
    let b = bridge.clone();
    app.on_resume_cancel(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::CancelResume);
    });
    let b = bridge.clone();
    app.on_take_screenshot(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::Screenshot);
    });
    let b = bridge.clone();
    app.on_set_volume(move |volume| {
        let _ = b.dispatch_playback_action(PlaybackAction::SetVolume(volume as f64));
    });
    let b = bridge.clone();
    app.on_volume_step(move |delta| {
        let _ = b.dispatch_playback_action(PlaybackAction::VolumeStep(delta as f64));
    });
    let b = bridge.clone();
    app.on_toggle_mute(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::ToggleMute);
    });
}

/// Subtitles, speed and languages: settings edit the defaults, the player
/// only the active title's override.
pub(super) fn wire_playback_defaults(
    app: &AppWindow,
    bridge: &Bridge,
    schedule_settings_save: impl Fn() + Clone + 'static,
) {
    // Settings edits defaults; OSD edits only the active title's override.
    let b = bridge.clone();
    let save_subtitle_defaults = schedule_settings_save.clone();
    app.on_default_subtitle_style_changed(move |index, value| {
        b.edit_subtitle_style(index, value, true);
        save_subtitle_defaults();
    });
    let b = bridge.clone();
    app.on_subtitle_style_changed(move |control, value| {
        let _ = b.dispatch_playback_action(PlaybackAction::SetSubtitleStyle {
            control,
            value: value as f64,
        });
    });
    let b = bridge.clone();
    app.on_playback_speed_changed(move |speed| {
        let _ = b.dispatch_playback_action(PlaybackAction::SetSpeed(speed as f64));
    });
    let b = bridge.clone();
    app.on_default_playback_speed_stepped(move |d| {
        let speed = nova_config::active_cache_settings().playback_speed;
        b.apply_default_playback_speed(nova_config::quantize_playback_speed(
            speed + d as f32 * nova_config::PLAYBACK_SPEED_STEP,
        ));
        schedule_settings_save();
    });
    let b = bridge.clone();
    app.on_playback_language_search(move |query, subtitles| {
        b.filter_playback_languages(query.as_str(), subtitles)
    });
    let b = bridge.clone();
    app.on_playback_language_picked(move |code, subtitles| {
        b.pick_default_playback_language(code.as_str(), subtitles)
    });
    let b = bridge.clone();
    app.on_playback_language_edited(move |code, action, subtitles| {
        b.edit_default_playback_language(code.as_str(), action, subtitles)
    });
    let b = bridge.clone();
    app.on_pick_subtitle_file(move || b.pick_subtitle_file());
    let b = bridge.clone();
    app.on_restore_playback_default(move |control| {
        let action = match control {
            0 => PlaybackAction::ResetAudioTrack,
            1 => PlaybackAction::ResetSubtitleTrack,
            2 => PlaybackAction::ResetSpeed,
            3 => PlaybackAction::ResetSubtitleStyle,
            4 => PlaybackAction::SetIntroSkipMode(-1),
            _ => return,
        };
        let _ = b.dispatch_playback_action(action);
    });
}

/// Tracks, bookmarks, gestures and picture controls.
pub(super) fn wire_playback_choices(
    app: &AppWindow,
    bridge: &Bridge,
    player: &crate::player::Player,
) {
    let b = bridge.clone();
    app.on_pick_secondary_sub_track(move |id| {
        let _ = b.dispatch_playback_action(PlaybackAction::SelectSecondarySubtitleTrack(id));
    });
    let b = bridge.clone();
    app.on_add_scene_bookmark(move |note| {
        b.dispatch_playback_action(PlaybackAction::AddBookmark {
            note: note.to_string(),
        })
        .is_ok()
    });
    let b = bridge.clone();
    app.on_delete_scene_bookmark(move |id| {
        b.dispatch_playback_action(PlaybackAction::DeleteBookmark { id: id.to_string() })
            .is_ok()
    });
    let b = bridge.clone();
    app.on_edit_scene_bookmark(move |id, note| {
        b.dispatch_playback_action(PlaybackAction::EditBookmark {
            id: id.to_string(),
            note: note.to_string(),
        })
        .is_ok()
    });
    let b = bridge.clone();
    app.on_try_another_stream(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::TryAnotherStream);
    });
    let b = bridge.clone();
    app.on_secondary_subtitle_position_changed(move |index| {
        let _ = b.dispatch_playback_action(PlaybackAction::SetSecondarySubtitlePosition(index));
    });

    // Transient rate preview (press-and-hold 2×): session only, never stored.
    let b = bridge.clone();
    app.on_playback_speed_preview(move |_speed| {
        let _ = b.dispatch_playback_action(PlaybackAction::BeginSpeedPreview);
    });
    let b = bridge.clone();
    app.on_playback_speed_preview_end(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::EndSpeedPreview);
    });

    // Android swipe gestures (brightness/volume); elsewhere these callbacks
    // never fire (the Slint side gates swipes on `is_android`).
    let b = bridge.clone();
    app.on_android_brightness_step(move |steps| {
        let _ = b.dispatch_playback_action(PlaybackAction::BrightnessStep(steps as f64 * 0.05));
    });

    let b = bridge.clone();
    app.on_android_volume_step(move |dir| {
        let _ = b.dispatch_playback_action(PlaybackAction::SystemVolumeStep(dir));
    });

    let b = bridge.clone();
    app.on_playback_speed_stepped(move |d| {
        let _ = b.dispatch_playback_action(PlaybackAction::SpeedStep(d));
    });

    let b = bridge.clone();
    app.on_pick_audio_track(move |idx| {
        let _ = b.dispatch_playback_action(PlaybackAction::SelectAudioTrack(idx));
    });
    let b = bridge.clone();
    app.on_pick_sub_track(move |idx| {
        let _ = b.dispatch_playback_action(PlaybackAction::SelectSubtitleTrack(idx));
    });

    let b = bridge.clone();
    app.on_pick_decoder(move |idx| {
        let _ = b.dispatch_playback_action(PlaybackAction::SetDecoder(idx));
    });

    // The settings modal opened — query mpv's live decoder state right
    // away so the submenu shows what is actually running, without waiting for
    // the 250 ms tick.
    #[cfg(any(target_os = "android", target_os = "windows", target_os = "linux"))]
    {
        let p = player.clone();
        app.on_settings_opened(move || p.refresh_decoder());
    }
    #[cfg(not(any(target_os = "android", target_os = "windows", target_os = "linux")))]
    {
        app.on_settings_opened(|| {});
    }

    let b = bridge.clone();
    app.on_toggle_fullscreen(move || {
        let _ = b.dispatch_playback_action(PlaybackAction::ToggleFullscreen);
    });

    #[cfg(feature = "desktop")]
    {
        let weak = app.as_weak();
        app.on_osd_opacity_changed(move |_| {
            if let Some(app) = weak.upgrade() {
                desktop_window::sync_cursor(&app);
            }
        });
    }

    let p = player.clone();
    app.on_subtitle_clearance_changed(move |fraction, opacity| {
        p.set_subtitle_clearance(fraction, opacity)
    });
    let p = player.clone();
    app.on_offer_clearance_changed(move |fraction| p.set_offer_clearance(fraction));
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>().on_picture_changed(
        move |scale, aspect, zoom, rotate| b.change_picture(scale, aspect, zoom, rotate),
    );
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_picture_reset(move || b.reset_picture());
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_picture_crop_changed(move |crop| b.change_picture_crop(crop));
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_stereo_downmix_override_changed(move |value| b.change_stereo_downmix_override(value));
    // TV Up Next card "Play now".
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_next_episode_play_now(move |token| b.play_next_episode_now(&token));
    // TV audio/subtitles sheet "Search online…".
    let b = bridge.clone();
    app.global::<crate::PlayerOsdBridge>()
        .on_search_online_subtitles(move || b.search_online_subtitles());
}

/// The player's own controls: previews, tracks and when they hide.
pub(super) fn wire_osd(app: &AppWindow, bridge: &Bridge) {
    // Hover previews: the timestamp under the cursor (seekbar) and the
    // volume percentage (volume slider). Formatting lives in Rust because
    // Slint has no int→string conversion for bindings.
    app.on_format_time(move |secs| SharedString::from(crate::player::format_time(secs as f64)));
    app.on_format_volume(move |v| SharedString::from(format!("{:.0}%", v.max(0.0))));

    let b = bridge.clone();
    app.on_tracks_popup_opened(move |kind| {
        if kind == 2 {
            let _ = b.dispatch_playback_action(PlaybackAction::RefreshSubtitleTracks);
        } else {
            b.player.refresh_tracks();
        }
    });

    // AppWindow owns the UI-thread hide timer so pause, interaction and live
    // preference changes re-arm the same policy used by headless UI tests.
    {
        let app_weak = app.as_weak();
        #[cfg(target_os = "android")]
        let osd_player = bridge.player.clone();
        app.on_osd_mouse_moved(move || {
            if let Some(app) = app_weak.upgrade() {
                app.set_osd_visible(true);
                app.invoke_restart_osd_hide();
                #[cfg(feature = "desktop")]
                desktop_window::sync_cursor(&app);
                // Release Android's content frame-rate request immediately
                // when controls wake, before the next native player tick.
                #[cfg(target_os = "android")]
                osd_player.notify_osd_activity();
            }
        });
    }
}
