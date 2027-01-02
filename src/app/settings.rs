//! Settings page: cache + torrent settings, maintenance.
use super::*;
use nova_config::DISK_CACHE_LIMITS;

/// Immutable producer input plus its exact allocation's receipt destination.
#[derive(Clone)]
pub(super) struct CapturedSettings {
    patch: field_edits::SettingsPatch,
    tracker: Arc<Mutex<field_edits::SettingsEdits>>,
}
impl CapturedSettings {
    fn capture(tracker: Arc<Mutex<field_edits::SettingsEdits>>, value: &impl Serialize) -> Self {
        let patch = tracker
            .lock()
            .unwrap()
            .capture(serde_json::to_value(value).unwrap());
        Self { patch, tracker }
    }
    pub(super) fn is_empty(&self) -> bool {
        self.patch.is_empty()
    }
    pub(super) fn save<T: Serialize + serde::de::DeserializeOwned + Default>(
        &self,
        owner: &profiles::ProfileStore,
        key: &str,
    ) -> Result<(), String> {
        if self.is_empty() {
            return Ok(());
        }
        self.save_inner::<T>(owner, key, false)
    }
    pub(super) fn save_admitted<T: Serialize + serde::de::DeserializeOwned + Default>(
        &self,
        owner: &profiles::ProfileStore,
        key: &str,
    ) -> Result<(), String> {
        self.save_inner::<T>(owner, key, true)
    }
    fn save_inner<T: Serialize + serde::de::DeserializeOwned + Default>(
        &self,
        owner: &profiles::ProfileStore,
        key: &str,
        admitted: bool,
    ) -> Result<(), String> {
        if self.is_empty() {
            return Ok(());
        }
        sync::persist_settings_patch::<T>(owner, key, &self.patch, admitted)?;
        self.tracker.lock().unwrap().acknowledge(&self.patch);
        Ok(())
    }
}
pub(super) fn capture_local_settings(value: &CacheSettings) -> Option<CapturedSettings> {
    profiles::capture()
        .session
        .map(|session| CapturedSettings::capture(session.settings_edits.clone(), value))
}
impl Bridge {
    pub(super) fn capture_torrent_edits(&self) -> CapturedSettings {
        self.capture_torrent_value(&active_torrent_settings())
    }
    fn capture_torrent_value(&self, value: &TorrentSettings) -> CapturedSettings {
        let tracker = {
            let mut slot = self.torrent_edits.lock().unwrap();
            slot.get_or_insert_with(|| {
                Arc::new(Mutex::new(field_edits::SettingsEdits::new(
                    serde_json::to_value(active_torrent_settings()).unwrap(),
                )))
            })
            .clone()
        };
        CapturedSettings::capture(tracker, value)
    }
    fn persist_torrent_edits(&self, value: &TorrentSettings) {
        let captured = self.capture_torrent_value(value);
        if let Err(error) = captured
            .save::<TorrentSettings>(&profiles::ProfileStore::capture(), TORRENT_SETTINGS_KEY)
        {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
    }
}

/// Installation-local presentation only: never a CacheSettings/sync/profile field.
/// Set while a debounced settings autosave has not yet run.
static SETTINGS_SAVE_PENDING: AtomicBool = AtomicBool::new(false);

/// Preserve switch delegates while their rows change so running thumb/color
/// animations survive a synchronous settings refresh. Rebuild on identity changes.
pub(super) fn update_control_rows<T: Clone + PartialEq + 'static>(
    current: slint::ModelRc<T>,
    rows: Vec<T>,
    same_id: impl Fn(&T, &T) -> bool,
) -> Option<slint::ModelRc<T>> {
    if let Some(model) = current.as_any().downcast_ref::<VecModel<T>>()
        && model.row_count() == rows.len()
        && model.iter().zip(&rows).all(|(old, new)| same_id(&old, new))
    {
        for (index, row) in rows.into_iter().enumerate() {
            if model.row_data(index).as_ref() != Some(&row) {
                model.set_row_data(index, row);
            }
        }
        None
    } else {
        Some(Rc::new(VecModel::from(rows)).into())
    }
}

/// One scan per cache, with repeated requests coalesced to the latest path.
/// Generations reject results computed before a clear or directory change.
#[derive(Default)]
pub(super) struct DiskUsageScan {
    generation: u64,
    running: bool,
    pending: Option<(u64, PathBuf)>,
}

impl DiskUsageScan {
    fn request(&mut self, path: PathBuf) -> Option<(u64, PathBuf)> {
        self.generation += 1;
        self.pending = Some((self.generation, path));
        if self.running {
            None
        } else {
            self.running = true;
            self.pending.take()
        }
    }

    fn next(&mut self) -> Option<(u64, PathBuf)> {
        let next = self.pending.take();
        self.running = next.is_some();
        next
    }
}

static CACHE_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn cancel_cache_rewrite() {
    CACHE_CANCEL.store(true, std::sync::atomic::Ordering::Release);
}

type ProtectedSettings = HashMap<String, HashMap<String, serde_json::Value>>;
static UNSUPPORTED_SETTINGS: Mutex<Option<ProtectedSettings>> = Mutex::new(None);

fn resolution_index(value: Option<u32>) -> i32 {
    match value {
        None => 0,
        Some(px) => nova_config::IMAGE_RESOLUTION_PRESETS
            .iter()
            .position(|candidate| *candidate == px)
            .map(|index| index as i32 + 1)
            .unwrap_or(0),
    }
}

fn resolution_value(index: i32) -> Option<u32> {
    match index {
        1..=9 => nova_config::IMAGE_RESOLUTION_PRESETS
            .get(index as usize - 1)
            .copied(),
        _ => None,
    }
}

pub(crate) fn protect_setting_field(field: &str, raw: serde_json::Value) {
    UNSUPPORTED_SETTINGS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .entry(profiles::storage_key("settings"))
        .or_default()
        .insert(field.to_string(), raw);
}

pub(crate) fn allow_setting_field(field: &str) {
    if let Some(fields) = UNSUPPORTED_SETTINGS
        .lock()
        .unwrap()
        .as_mut()
        .and_then(|values| values.get_mut(&profiles::storage_key("settings")))
    {
        if field == "cache" {
            for key in [
                "cache_images",
                "enabled",
                "format",
                "quality",
                "avif_quality",
                "jxl_quality",
                "jxl_lossless_jpeg",
                "detail_poster_max_side",
                "detail_backdrop_max_side",
                "episode_thumbnail_max_side",
                "player_episode_backdrop_max_side",
                "lru_cache_mb",
            ] {
                fields.remove(key);
            }
        } else {
            fields.remove(field);
        }
    }
}

pub(crate) fn preserve_unsupported_settings(_old: Option<&str>, new: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(new) else {
        return new.to_string();
    };
    if let (Some(map), Some(fields)) = (
        value.as_object_mut(),
        UNSUPPORTED_SETTINGS
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|values| values.get(&profiles::storage_key("settings"))),
    ) {
        for (field, raw) in fields {
            map.insert(field.clone(), raw.clone());
        }
    }
    value.to_string()
}

pub(crate) fn recover_settings(value: serde_json::Value) -> Option<CacheSettings> {
    recover_settings_with_protection(value, |_| true)
}
/// Semantic notification preparation must not protect a value from a write
/// attempt that may fail. Only durable recovery records protected raw intent.
pub(super) fn effective_settings(value: serde_json::Value) -> Option<CacheSettings> {
    recover_settings_with_protection(value, |_| false)
}
/// Read a stored settings blob for a value inside it. A field this build
/// cannot read (a newer build's language, accent or format variant) falls
/// back to its default instead of failing the whole blob.
pub(super) fn settings_from_str(raw: &str) -> Option<CacheSettings> {
    serde_json::from_str(raw).ok().or_else(|| {
        serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(effective_settings)
    })
}
pub(super) fn recover_settings_for_patch(
    value: serde_json::Value,
    patch: &field_edits::SettingsPatch,
) -> Option<(CacheSettings, Vec<String>)> {
    let protected: HashSet<String> = UNSUPPORTED_SETTINGS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|owners| owners.get(&profiles::storage_key("settings")))
        .map(|fields| fields.keys().cloned().collect())
        .unwrap_or_default();
    // An explicit allowed edit may replace its old future value. Unrelated
    // edits discover/retain unsupported raw fields without adopting defaults.
    let recovered = recover_settings_with_protection(value, |field| {
        protected.contains(field) || !patch.touches(field)
    })?;
    let allowed = patch
        .touched_fields()
        .filter(|field| !protected.contains(*field))
        .map(str::to_owned)
        .collect();
    Some((recovered, allowed))
}
fn recover_settings_with_protection(
    value: serde_json::Value,
    protect: impl Fn(&str) -> bool,
) -> Option<CacheSettings> {
    let source = value.as_object()?;
    // Losing unreadable policy could publish device overrides as account values.
    if source.get("sync_overrides").is_some_and(|v| !v.is_object()) {
        return None;
    }
    let mut current = serde_json::to_value(CacheSettings::default()).ok()?;
    if !source.contains_key("background_style")
        && let Some(black) = source
            .get("true_black")
            .and_then(serde_json::Value::as_bool)
    {
        current["background_style"] =
            serde_json::json!(nova_config::BackgroundStyle::from_true_black(black));
    }
    // Recovery starts from a fully populated default object. Preserve the
    // deserializer's legacy rule by restoring the historical player size only
    // when the old key is true and the newer field was absent in the source.
    if !source.contains_key("player_episode_backdrop_max_side")
        && source.get("downscale").and_then(serde_json::Value::as_bool) == Some(true)
    {
        current["player_episode_backdrop_max_side"] = serde_json::json!(1024);
    }
    for (key, value) in source {
        let mut trial = current.clone();
        trial.as_object_mut()?.insert(key.clone(), value.clone());
        if serde_json::from_value::<CacheSettings>(trial.clone()).is_ok() {
            current = trial;
        } else {
            if protect(key) {
                protect_setting_field(key, value.clone());
            }
            storage::report(storage::Error::new(
                storage::ErrorKind::Schema,
                format!("unsupported settings field {key}; raw value retained"),
            ));
        }
    }
    serde_json::from_value(current).ok()
}

impl Bridge {
    /// Wire the Settings page to an application-owned timer. Return the same
    /// scheduler for playback-rate edits, which share the settings snapshot.
    pub(super) fn wire_settings_autosave(&self) -> impl Fn() + Clone + 'static {
        let timer = Rc::new(slint::Timer::default());
        let b = self.clone();
        let schedule = move || {
            let b = b.clone();
            let context = profiles::capture();
            SETTINGS_SAVE_PENDING.store(true, Ordering::Release);
            timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(600),
                move || {
                    if profiles::is_current(&context) {
                        b.persist_settings();
                    }
                },
            );
        };
        if let Some(app) = self.app() {
            app.on_settings_search_matches(|query, haystack| {
                nova_ui::settings_search_matches(&query, &haystack)
            });
            let b = self.clone();
            let callback_schedule = schedule.clone();
            app.on_save_settings(move || {
                if !b.require_profile_management() {
                    return;
                }
                b.capture_settings();
                callback_schedule();
            });
            let b = self.clone();
            let callback_schedule = schedule.clone();
            app.on_settings_edited(move |field| {
                if !b.require_profile_management() {
                    return;
                }
                // Onboarding retains its compact Dark/True black choice.
                let field = if field == "true_black" {
                    if let Some(app) = b.app() {
                        app.set_background_style_index(if app.get_true_black() { 2 } else { 0 });
                    }
                    SharedString::from("background_style")
                } else {
                    field
                };
                if field == "screen_margins" {
                    if let Some(app) = b.app() {
                        let margins = app.get_screen_margins_index().clamp(0, 2);
                        // Device-local like the interface mode: TVs differ.
                        write_json("screen_margins", &margins);
                        app.global::<nova_ui::InterfaceStyle>()
                            .set_screen_margins(margins);
                    }
                    return;
                }
                if field == effects::KEY {
                    if let Some(app) = b.app() {
                        let index = app.get_reduce_effects_index().clamp(0, 2);
                        // Device-local: it describes this device's hardware.
                        write_json(effects::KEY, &index);
                        effects::apply(&app, index);
                        Bridge::sync_feathered_backdrop(&app);
                        b.apply_animations(&active_cache_settings());
                    }
                    return;
                }
                if field == effects::VIDEO_KEY {
                    if let Some(app) = b.app() {
                        let index = app
                            .global::<crate::SettingsBridge>()
                            .get_video_rendering_index()
                            .clamp(0, 2);
                        // Device-local: it describes this device's hardware.
                        write_json(effects::VIDEO_KEY, &index);
                        b.player.set_light_rendering(effects::light_video(index));
                    }
                    return;
                }
                if field == "interface_mode" {
                    if let Some(app) = b.app() {
                        let mode =
                            nova_config::InterfaceMode::from_index(app.get_interface_mode_index());
                        // Keep this preference outside the synced settings object.
                        write_json("interface_mode", &mode);
                        apply_interface_mode(&app, mode);
                    }
                    return;
                }
                allow_setting_field(&field);
                if let Some(session) = profiles::capture().session {
                    // Choosing the effective fallback still replaces an
                    // explicitly allowed unsupported raw choice.
                    session.settings_edits.lock().unwrap().choose(&field);
                }
                b.capture_settings();
                let settings = b.shared.lock().unwrap().cache_settings.clone();
                notify_setting_choice(&field, &settings);
                if field == "picture_scale" || field == "picture_aspect" {
                    // A playing title without its own Picture choice follows the new default.
                    b.refresh_picture(false);
                }
                callback_schedule();
            });
        }
        self.bind_setting_sync();
        schedule
    }

    /// Only explicit durable/bootstrap publication establishes an applied
    /// baseline. Rendering controls must never consume an unpersisted edit.
    pub(super) fn install_applied_settings(&self, settings: &CacheSettings) {
        if let Some(session) = profiles::capture().session {
            session
                .settings_edits
                .lock()
                .unwrap()
                .install_applied(serde_json::to_value(settings).unwrap());
        }
    }

    /// Mirror the stored cache settings onto the Settings page controls.
    pub(super) fn settings_to_ui(&self) {
        let settings = self.shared.lock().unwrap().cache_settings.clone();
        self.tracking_completion_preferences(settings.completion_rating_prompts_enabled);
        self.invalidate_home_pending_logo();
        if let Some(app) = self.app() {
            app.set_persistence_failed(storage::last_error().is_some());
            app.set_cache_images(settings.cache_images);
            let mut limits = DISK_CACHE_LIMITS
                .iter()
                .map(|limit| match limit {
                    None => SharedString::from(text::tr("Unlimited")),
                    Some(mb) if *mb >= 1024 => format!("{} GiB", mb / 1024).into(),
                    Some(mb) => format!("{mb} MiB").into(),
                })
                .collect::<Vec<_>>();
            let limit_index = DISK_CACHE_LIMITS
                .iter()
                .position(|value| *value == settings.image_disk_cache_limit_mb)
                .unwrap_or_else(|| {
                    limits.push(
                        format!(
                            "{} MiB",
                            settings.image_disk_cache_limit_mb.unwrap_or_default()
                        )
                        .into(),
                    );
                    limits.len() - 1
                });
            app.set_cache_disk_limit_names(Rc::new(VecModel::from(limits)).into());
            app.set_cache_disk_limit_index(limit_index as i32);
            app.set_cache_enabled(settings.enabled);
            app.set_cache_format_index(match settings.format {
                CacheImageFormat::Jpeg => 0,
                CacheImageFormat::Webp => 1,
                CacheImageFormat::Avif => 2,
                CacheImageFormat::JxlLossless | CacheImageFormat::JxlLossy => 3,
            });
            app.set_cache_quality(settings.quality as f32);
            app.set_cache_avif_quality(settings.avif_quality as f32);
            app.set_cache_jxl_quality(settings.jxl_quality as f32);
            app.set_detail_poster_resolution_index(resolution_index(
                settings.detail_poster_max_side,
            ));
            app.set_detail_backdrop_resolution_index(resolution_index(
                settings.detail_backdrop_max_side,
            ));
            app.set_episode_thumbnail_resolution_index(resolution_index(
                settings.episode_thumbnail_max_side,
            ));
            app.set_player_episode_backdrop_resolution_index(resolution_index(
                settings.player_episode_backdrop_max_side,
            ));
            app.set_cache_date_relative(settings.date_relative);
            app.set_cache_show_unwatched_thumbs(settings.show_unwatched_thumbs);
            app.set_spoiler_protection(settings.spoiler_protection);
            app.set_include_specials_in_progress(settings.include_specials_in_progress);
            app.set_cache_lru_mb(settings.lru_cache_mb as f32);
            app.set_cache_prefetch_metadata(settings.prefetch_metadata);
            app.set_tmdb_api_key(settings.tmdb_api_key.clone().into());
            app.set_discover_min_cols(settings.discover_min_cols as i32);
            app.set_discover_catalog_addon_names(settings.discover_catalog_addon_names);
            app.set_home_continue_enabled(
                settings.home_row_enabled(&HomeRowSource::ContinueWatching),
            );
            app.set_home_upcoming_enabled(settings.home_row_enabled(&HomeRowSource::Upcoming));
            app.set_home_episode_artwork(settings.home_episode_artwork);
            app.set_home_landscape_cards(settings.home_landscape_cards);
            app.set_home_resume_hero(settings.home_resume_hero);
            app.set_calendar_episode_artwork(settings.calendar_episode_artwork);
            app.set_downloads_episode_artwork(settings.downloads_episode_artwork);
            app.set_player_episode_artwork(settings.player_episode_artwork);
            app.set_home_devices_enabled(settings.home_devices_enabled);
            app.set_remote_control_enabled(settings.remote_control_enabled);
            app.set_completion_rating_prompts_enabled(settings.completion_rating_prompts_enabled);
            app.set_library_min_cols(settings.library_min_cols as i32);
            app.set_library_card_facts(settings.library_card_facts);
            app.set_library_card_facts(settings.library_card_facts);
            app.set_android_hwdec_index(settings.android_hwdec.index());
            app.set_desktop_hwdec_index(settings.desktop_hwdec.supported().index());
            app.set_player_backend_index(if settings.uses_external_player() {
                1
            } else {
                0
            });
            app.set_desktop_external_app_index(settings.desktop_external_app.index());
            app.set_playback_speed(settings.playback_speed);
            app.set_subtitle_style(slint::ModelRc::new(slint::VecModel::from(
                self.player
                    .resolve_subtitle_style(settings.subtitle_style)
                    .values()
                    .to_vec(),
            )));
            app.set_auto_retry_streams(settings.auto_retry_streams);
            app.set_dialogue_boost(settings.dialogue_boost);
            app.set_loudness_normalization(settings.loudness_normalization);
            app.set_night_mode(settings.night_mode);
            app.set_stereo_downmix(settings.stereo_downmix);
            app.set_library_kind(i32::from(settings.library_kind.min(2)));
            app.set_screenshot_format_index(settings.screenshot_format.index());
            app.set_screenshot_jpeg_quality(settings.screenshot_jpeg_quality.clamp(1, 100) as f32);
            app.set_screenshot_webp_quality(settings.screenshot_webp_quality.clamp(1, 100) as f32);
            app.set_screenshot_avif_quality(settings.screenshot_avif_quality.clamp(1, 100) as f32);
            app.set_screenshot_jxl_quality(settings.screenshot_jxl_quality.clamp(1, 100) as f32);
            app.set_screenshot_show_folder(settings.screenshot_show_folder);
            app.set_default_audio_language(settings.default_audio_language.clone().into());
            app.set_default_subtitle_language(settings.default_subtitle_language.clone().into());
            self.filter_playback_languages("", false);
            self.filter_playback_languages("", true);
            app.set_android_auto_continue(settings.android_auto_continue);
            app.set_android_pip_enabled(settings.android_pip_enabled);
            app.set_android_auto_rotate(settings.android_auto_rotate);
            #[cfg(target_os = "android")]
            self.player
                .set_android_auto_rotate(settings.android_auto_rotate);
            app.set_intro_skip_mode_index(settings.intro_skip_mode.index());
            app.set_intro_skip_confidence_index(settings.intro_skip_confidence.index());
            let bridge = app.global::<crate::SettingsBridge>();
            bridge.set_picture_scale_index(i32::from(settings.picture_scale));
            bridge.set_picture_aspect_index(i32::from(settings.picture_aspect));
            bridge.set_control_bar_index(settings.control_bar.index());
            let video_rendering = effects::stored_video_index();
            bridge.set_video_rendering_index(video_rendering);
            self.player
                .set_light_rendering(effects::light_video(video_rendering));
            app.set_prefetch_next_episode_streams(settings.prefetch_next_episode_streams);
            app.set_show_chapters(settings.show_chapters);
            app.set_keep_controls_visible_while_paused(settings.keep_controls_visible_while_paused);
            app.set_show_stream_loading_text(settings.show_stream_loading_text);
            app.set_casting_remux_buffer_index(settings.casting_remux_buffer.index());
            app.set_auto_next_episode(settings.auto_next_episode);
            app.set_auto_next_episode_remote(settings.auto_next_episode_remote);
            app.set_episode_start_index(match settings.episode_start_behavior {
                EpisodeStartBehavior::StartOver => 0,
                EpisodeStartBehavior::Resume => 1,
                EpisodeStartBehavior::Ask => 2,
            });
            app.set_background_style_index(settings.background_style.index());
            app.set_true_black(
                settings.background_style == nova_config::BackgroundStyle::TrueBlack,
            );
            app.set_accent_color(settings.accent_color.index());
            apply_shape_styles(&app, &settings);
            app.set_status_bar_gradient(settings.status_bar_gradient.min(100) as f32);
            app.set_transparent_navbar(settings.transparent_navbar);
            app.set_home_backdrop_size(settings.home_backdrop_size.index());
            app.set_detail_backdrop_size(settings.detail_backdrop_size.index());
            app.set_hero_title_alignment(settings.hero_title_alignment.index());
            apply_detail_background(&app, &settings);
            app.set_episode_title_placement_index(settings.episode_title_placement.index());
            app.set_episode_list_style_index(settings.episode_list_style.index());
            app.set_library_category_style_index(settings.library_category_style.index());
            app.set_animations(settings.animations);
            app.set_anim_transitions(settings.anim_transitions);
            app.set_anim_hover(settings.anim_hover);
            app.set_anim_player(settings.anim_player);
            app.set_anim_nav_slide(settings.anim_nav_slide);
            app.set_anim_content(settings.anim_content);
            let mode =
                read_json::<nova_config::InterfaceMode>("interface_mode").unwrap_or_default();
            app.set_interface_mode_index(mode.index());
            apply_interface_mode(&app, mode);
            let margins = read_json::<i32>("screen_margins").unwrap_or(2).clamp(0, 2);
            app.set_screen_margins_index(margins);
            app.global::<nova_ui::InterfaceStyle>()
                .set_screen_margins(margins);
            let reduce_effects = effects::stored_index();
            app.set_reduce_effects_index(reduce_effects);
            effects::apply(&app, reduce_effects);
            Bridge::sync_feathered_backdrop(&app);
            effects::init_screen_side();
            app.set_language_index(settings.language.index());
            app.set_language_names(
                Rc::new(VecModel::<SharedString>::from(language_labels())).into(),
            );
        }
        self.player.update_audio_processing(&settings);
        self.refresh_stereo_downmix(false);
        self.download_settings_to_ui();
        self.apply_theme(&settings);
        self.apply_animations(&settings);
        self.apply_language(&settings);
        self.apply_catalog_labels_to_ui();
        self.apply_home_catalog_rows();
        self.refresh_setting_sync();
        self.refresh_cache_disk_usage();
        self.apply_category_rows();
        self.refresh_stream_filter_settings();
        self.refresh_stream_preferences_policy();
        self.refresh_catalog_grouping_settings();
        self.refresh_catalog_grouping_policy();
        self.refresh_smart_collections();
        if let Some(app) = self.app() {
            if app.get_stream_selector_open() {
                self.apply_stream_filter();
            }
            if app.get_show_library() && !self.shared.lock().unwrap().restoring_models {
                self.apply_library_to_ui();
            }
        }
    }

    /// Apply the effective palette to all mounted pages.
    pub(super) fn apply_theme(&self, settings: &CacheSettings) {
        if let Some(app) = self.app() {
            nova_ui::apply_theme(
                &app,
                settings.background_style == nova_config::BackgroundStyle::TrueBlack,
            );
        }
    }

    /// Push animation switches into the shared global for immediate feedback.
    pub(super) fn apply_animations(&self, settings: &CacheSettings) {
        if let Some(app) = self.app() {
            let anim = app.global::<crate::Anim>();
            anim.set_enabled(settings.animations);
            // Reduced effects also make page transitions and artwork fades
            // instant (every slide/fade reads these durations) without
            // touching the stored switches, so turning them back restores the
            // choice. A fading poster is a translucent layer redrawn every
            // frame: a screenful landing at once froze a TV box for seconds.
            let reduced = app.global::<nova_ui::Effects>().get_reduced();
            anim.set_transitions(settings.anim_transitions && !reduced);
            anim.set_hover(settings.anim_hover);
            anim.set_player(settings.anim_player);
            anim.set_nav_slide(settings.anim_nav_slide);
            anim.set_content(settings.anim_content && !reduced);
        }
    }

    /// Mirror the torrent settings (Settings → Torrents) into the UI.
    pub(super) fn torrent_settings_to_ui(&self) {
        let settings = active_torrent_settings();
        let mut slot = self.torrent_edits.lock().unwrap();
        slot.get_or_insert_with(|| {
            Arc::new(Mutex::new(field_edits::SettingsEdits::new(
                serde_json::to_value(&settings).unwrap(),
            )))
        });
        drop(slot);
        if let Some(app) = self.app() {
            app.set_torrent_enabled(settings.enabled);
            app.set_torrent_dir(SharedString::from(&settings.dir));
            app.set_torrent_max_mb(settings.max_mb as f32);
            app.set_torrent_down_limit(settings.down_limit_kbps as f32);
            app.set_torrent_no_cache(settings.no_cache);
            app.set_torrent_ram_buffer_mb((settings.ram_buffer_bytes() / (1024 * 1024)) as f32);
            if app.get_stream_selector_open() {
                self.apply_stream_filter();
            }
        }
        self.refresh_torrent_disk_usage();
    }

    /// Refresh the Settings page torrent-cache readout. Native only.
    pub(super) fn refresh_torrent_disk_usage(&self) {
        self.refresh_disk_usage(true);
    }

    /// Apply a change to the torrent settings: persist + update runtime cache
    /// + refresh the UI readouts. Torrent settings autosave, like the grid
    ///   settings.
    pub(super) fn update_torrent_settings(&self, f: impl FnOnce(&mut TorrentSettings)) {
        let mut settings = active_torrent_settings();
        f(&mut settings);
        settings.ram_buffer_mb = settings.ram_buffer_bytes() / (1024 * 1024);
        self.persist_torrent_edits(&settings);
        *CURRENT_TORRENT_SETTINGS.lock().unwrap() = settings.clone();
        sync_torrent_engine(&settings);
        self.torrent_settings_to_ui();
    }

    /// Home does not need cache accounting. Scan when Settings is mounted,
    /// then publish on the UI thread without blocking navigation or painting.
    pub(super) fn refresh_cache_disk_usage(&self) {
        self.refresh_disk_usage(false);
    }

    fn refresh_disk_usage(&self, torrent: bool) {
        if !self.app().is_some_and(|app| app.get_show_settings()) {
            return;
        }
        let (scan, path) = if torrent {
            (self.torrent_usage_scan.clone(), torrent_cache_dir())
        } else {
            (self.image_usage_scan.clone(), poster_cache_dir())
        };
        let Some(mut request) = scan.lock().unwrap().request(path) else {
            return;
        };
        let b = self.clone();
        thread::spawn(move || {
            loop {
                let (generation, path) = request;
                let (bytes, files) = {
                    if torrent {
                        (crate::torrent::cache_bytes(&path), 0)
                    } else {
                        poster_cache_disk_usage(&path)
                    }
                };
                let b = b.clone();
                let published_scan = scan.clone();
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    if published_scan.lock().unwrap().generation != generation {
                        return;
                    }
                    if let Some(app) = b.app() {
                        // The torrent cache is one tree whose file count is not scanned.
                        let text = if torrent {
                            nova_download::format_bytes(bytes).into()
                        } else {
                            format_disk_usage(bytes, files).into()
                        };
                        // MiB for the storage meters on Caches and Network.
                        let used_mb = bytes as f32 / (1024.0 * 1024.0);
                        let settings_ui = app.global::<crate::SettingsBridge>();
                        if torrent && torrent_cache_dir() == path {
                            app.set_torrent_disk_usage(text);
                            settings_ui.set_torrent_disk_used_mb(used_mb);
                        } else if !torrent && poster_cache_dir() == path {
                            app.set_cache_disk_usage(text);
                            settings_ui.set_cache_disk_used_mb(used_mb);
                        }
                    }
                });
                let Some(next) = scan.lock().unwrap().next() else {
                    break;
                };
                request = next;
            }
        });
    }

    pub(super) fn show_settings_page(&self) {
        if !self.request_settings_management() {
            return;
        }
        if let Some(app) = self.app() {
            app.set_show_about(false);
            app.set_show_home(false);
            app.set_show_library(false);
            app.set_show_settings(true);
        }
        self.settings_to_ui();
        self.refresh_torrent_disk_usage();
        self.apply_addon_rows();
        self.downloads_list_to_ui();
        ensure_device_name();
        self.sync_status_to_ui();
    }

    /// Capture controls into authoritative memory before navigation or a
    /// remote refresh can replace them. Only the disk snapshot is debounced.
    pub(super) fn capture_settings(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let quality = (app.get_cache_quality().round() as i32).clamp(1, 100) as u8;
        let format = match app.get_cache_format_index() {
            ..=0 => CacheImageFormat::Jpeg,
            2 => CacheImageFormat::Avif,
            3 => CacheImageFormat::JxlLossy,
            _ => CacheImageFormat::Webp,
        };
        let settings = {
            let state = self.shared.lock().unwrap();
            CacheSettings {
                catalog_grouping_default: state.cache_settings.catalog_grouping_default,
                catalog_grouping_infer_series: state.cache_settings.catalog_grouping_infer_series,
                catalog_grouping_overrides: state.cache_settings.catalog_grouping_overrides.clone(),
                stream_filters: state.cache_settings.stream_filters.clone(),
                smart_collections: state.cache_settings.smart_collections.clone(),
                title_progress: state.cache_settings.title_progress.clone(),
                include_specials_in_progress: app.get_include_specials_in_progress(),
                tmdb_api_key: app.get_tmdb_api_key().trim().to_owned(),
                cache_images: app.get_cache_images(),
                image_disk_cache_limit_mb: DISK_CACHE_LIMITS
                    .get(app.get_cache_disk_limit_index().max(0) as usize)
                    .copied()
                    .unwrap_or(state.cache_settings.image_disk_cache_limit_mb),
                enabled: app.get_cache_enabled(),
                format,
                quality,
                avif_quality: (app.get_cache_avif_quality().round() as i32).clamp(1, 100) as u8,
                jxl_quality: (app.get_cache_jxl_quality().round() as i32).clamp(1, 100) as u8,
                jxl_lossless_jpeg: false,
                detail_poster_max_side: resolution_value(app.get_detail_poster_resolution_index()),
                detail_backdrop_max_side: resolution_value(
                    app.get_detail_backdrop_resolution_index(),
                ),
                episode_thumbnail_max_side: resolution_value(
                    app.get_episode_thumbnail_resolution_index(),
                ),
                player_episode_backdrop_max_side: resolution_value(
                    app.get_player_episode_backdrop_resolution_index(),
                ),
                date_relative: app.get_cache_date_relative(),
                show_unwatched_thumbs: app.get_cache_show_unwatched_thumbs(),
                spoiler_protection: app.get_spoiler_protection(),
                lru_cache_mb: (app.get_cache_lru_mb().round() as i32).clamp(32, 512) as u32,
                prefetch_metadata: app.get_cache_prefetch_metadata(),
                categories: state.cache_settings.categories.clone(),
                status_categories: state.cache_settings.status_categories.clone(),
                library_kind: state.cache_settings.library_kind,
                home_catalog_sources: state.cache_settings.home_catalog_sources.clone(),
                home_row_sources: state.cache_settings.home_row_sources.clone(),
                home_rows: state.cache_settings.home_rows.clone(),
                home_recommendations_migrated: state.cache_settings.home_recommendations_migrated,
                home_recommendations_hidden: state
                    .cache_settings
                    .home_recommendations_hidden
                    .clone(),
                home_continue_enabled: app.get_home_continue_enabled(),
                home_upcoming_enabled: app.get_home_upcoming_enabled(),
                home_episode_artwork: app.get_home_episode_artwork(),
                home_landscape_cards: app.get_home_landscape_cards(),
                home_resume_hero: app.get_home_resume_hero(),
                calendar_episode_artwork: app.get_calendar_episode_artwork(),
                downloads_episode_artwork: app.get_downloads_episode_artwork(),
                player_episode_artwork: app.get_player_episode_artwork(),
                home_devices_enabled: app.get_home_devices_enabled(),
                remote_control_enabled: app.get_remote_control_enabled(),
                completion_rating_prompts_enabled: app.get_completion_rating_prompts_enabled(),
                discover_min_cols: app.get_discover_min_cols().clamp(2, 6) as u32,
                discover_catalog_addon_names: app.get_discover_catalog_addon_names(),
                library_min_cols: app.get_library_min_cols().clamp(2, 6) as u32,
                library_card_facts: app.get_library_card_facts(),
                android_hwdec: AndroidHwdec::from_index(app.get_android_hwdec_index()),
                desktop_hwdec: nova_config::DesktopHwdec::from_index(app.get_desktop_hwdec_index())
                    .supported(),
                player_external: if cfg!(target_os = "android") {
                    app.get_player_backend_index() == 1
                } else {
                    state.cache_settings.player_external
                },
                desktop_external_app: DesktopExternalApp::from_index(
                    app.get_desktop_external_app_index(),
                ),
                playback_speed: nova_config::round_playback_speed(app.get_playback_speed()),
                // Subtitle callbacks edit the typed backend value. Copying its
                // UI readouts would persist native defaults as explicit edits.
                subtitle_style: state.cache_settings.subtitle_style,
                auto_retry_streams: app.get_auto_retry_streams(),
                dialogue_boost: app.get_dialogue_boost(),
                loudness_normalization: app.get_loudness_normalization(),
                night_mode: app.get_night_mode(),
                stereo_downmix: app.get_stereo_downmix(),
                screenshot_format: nova_config::ScreenshotFormat::from_index(
                    app.get_screenshot_format_index(),
                ),
                screenshot_jpeg_quality: (app.get_screenshot_jpeg_quality().round() as i32)
                    .clamp(1, 100) as u8,
                screenshot_webp_quality: (app.get_screenshot_webp_quality().round() as i32)
                    .clamp(1, 100) as u8,
                screenshot_avif_quality: (app.get_screenshot_avif_quality().round() as i32)
                    .clamp(1, 100) as u8,
                screenshot_jxl_quality: (app.get_screenshot_jxl_quality().round() as i32)
                    .clamp(1, 100) as u8,
                screenshot_show_folder: app.get_screenshot_show_folder(),
                default_audio_language: app.get_default_audio_language().to_string(),
                default_subtitle_language: app.get_default_subtitle_language().to_string(),
                android_auto_continue: app.get_android_auto_continue(),
                android_pip_enabled: app.get_android_pip_enabled(),
                android_auto_rotate: app.get_android_auto_rotate(),
                intro_skip_mode: nova_config::IntroSkipMode::from_index(
                    app.get_intro_skip_mode_index(),
                )
                .unwrap_or_default(),
                intro_skip_confidence: nova_config::IntroSkipConfidence::from_index(
                    app.get_intro_skip_confidence_index(),
                )
                .unwrap_or_default(),
                picture_scale: app
                    .global::<crate::SettingsBridge>()
                    .get_picture_scale_index()
                    .clamp(0, 3) as u8,
                picture_aspect: app
                    .global::<crate::SettingsBridge>()
                    .get_picture_aspect_index()
                    .clamp(0, 6) as u8,
                control_bar: nova_config::ControlBar::from_index(
                    app.global::<crate::SettingsBridge>()
                        .get_control_bar_index(),
                ),
                prefetch_next_episode_streams: app.get_prefetch_next_episode_streams(),
                show_chapters: app.get_show_chapters(),
                keep_controls_visible_while_paused: app.get_keep_controls_visible_while_paused(),
                show_stream_loading_text: app.get_show_stream_loading_text(),
                casting_remux_buffer: nova_config::CastingRemuxBuffer::from_index(
                    app.get_casting_remux_buffer_index(),
                )
                .unwrap_or_default(),
                auto_next_episode: app.get_auto_next_episode(),
                auto_next_episode_remote: app.get_auto_next_episode_remote(),
                episode_start_behavior: match app.get_episode_start_index() {
                    0 => EpisodeStartBehavior::StartOver,
                    2 => EpisodeStartBehavior::Ask,
                    _ => EpisodeStartBehavior::Resume,
                },
                sync_overrides: state.cache_settings.sync_overrides.clone(),
                background_style: nova_config::BackgroundStyle::from_index(
                    app.get_background_style_index(),
                ),
                accent_color: nova_config::AccentColor::from_index(app.get_accent_color()),
                card_style: Some(nova_config::CardStyle::from_index(
                    app.get_card_style_index(),
                )),
                episode_title_placement: nova_config::EpisodeTitlePlacement::from_index(
                    app.get_episode_title_placement_index(),
                ),
                button_style: Some(nova_config::ButtonStyle::from_index(
                    app.get_button_style_index(),
                )),
                compact_cards: app.get_compact_cards(),
                episode_list_style: nova_config::EpisodeListStyle::from_index(
                    app.get_episode_list_style_index(),
                ),
                library_category_style: nova_config::LibraryCategoryStyle::from_index(
                    app.get_library_category_style_index(),
                ),
                // Legacy radii: kept as read, never written (skip_serializing).
                button_corner_radius: state.cache_settings.button_corner_radius,
                card_corner_radius: state.cache_settings.card_corner_radius,
                card_spacing: state.cache_settings.card_spacing,
                status_bar_gradient: app.get_status_bar_gradient().round().clamp(0.0, 100.0) as u32,
                transparent_navbar: app.get_transparent_navbar(),
                home_backdrop_size: BackdropSize::from_index(app.get_home_backdrop_size()),
                detail_backdrop_size: BackdropSize::from_index(app.get_detail_backdrop_size()),
                hero_title_alignment: nova_config::HeroTitleAlignment::from_index(
                    app.get_hero_title_alignment(),
                ),
                detail_background: nova_config::DetailBackground::from_index(
                    app.get_detail_background(),
                ),
                detail_background_scroll: nova_config::DetailBackgroundScroll::from_index(
                    app.get_detail_background_scroll(),
                ),
                animations: app.get_animations(),
                anim_transitions: app.get_anim_transitions(),
                anim_hover: app.get_anim_hover(),
                anim_player: app.get_anim_player(),
                anim_nav_slide: app.get_anim_nav_slide(),
                anim_content: app.get_anim_content(),
                language: Language::from_index(app.get_language_index()),
            }
        };
        // Grids read these props live, so they update the moment settings
        // autosave (no need to reopen the page).
        app.set_discover_min_cols(settings.discover_min_cols as i32);
        app.set_library_min_cols(settings.library_min_cols as i32);
        apply_shape_styles(&app, &settings);
        app.set_status_bar_gradient(settings.status_bar_gradient as f32);
        app.set_transparent_navbar(settings.transparent_navbar);
        app.set_home_backdrop_size(settings.home_backdrop_size.index());
        app.set_detail_backdrop_size(settings.detail_backdrop_size.index());
        app.set_hero_title_alignment(settings.hero_title_alignment.index());
        apply_detail_background(&app, &settings);
        app.set_episode_title_placement_index(settings.episode_title_placement.index());
        app.set_episode_list_style_index(settings.episode_list_style.index());
        app.set_library_category_style_index(settings.library_category_style.index());
        let progress_scope_changed = {
            let mut state = self.shared.lock().unwrap();
            let progress_scope_changed = state.cache_settings.include_specials_in_progress
                != settings.include_specials_in_progress
                || state.cache_settings.title_progress != settings.title_progress;
            let spoiler_changed = state.cache_settings.spoiler_protection
                != settings.spoiler_protection
                || state.cache_settings.show_unwatched_thumbs != settings.show_unwatched_thumbs;
            let remote_changed =
                state.cache_settings.remote_control_enabled != settings.remote_control_enabled;
            // Card shape and artwork choose each episode card's image URL.
            let home_art_changed = state.cache_settings.home_landscape_cards
                != settings.home_landscape_cards
                || state.cache_settings.home_episode_artwork != settings.home_episode_artwork;
            let downloads_art_changed = state.cache_settings.downloads_episode_artwork
                != settings.downloads_episode_artwork;
            state.cache_settings = settings.clone();
            drop(state);
            if downloads_art_changed && !spoiler_changed {
                self.refresh_downloads_page();
            }
            if home_art_changed && !spoiler_changed {
                set_active_cache_settings(settings.clone());
                self.apply_home_to_ui();
            }
            if spoiler_changed {
                if settings.spoiler_protection {
                    release_reminders::cancel_profile_notifications(
                        profiles::ProfileStore::capture().id(),
                    );
                }
                self.refresh_spoiler_presentation();
            }
            if remote_changed {
                self.remote_control_policy_changed(settings.remote_control_enabled);
            }
            progress_scope_changed
        };
        self.tracking_completion_preferences(settings.completion_rating_prompts_enabled);
        set_active_cache_settings(settings.clone());
        self.player.update_audio_processing(&settings);
        self.refresh_stereo_downmix(false);
        if self.refresh_stream_preferences_policy() {
            self.refresh_stream_filter_settings();
        }
        self.refresh_catalog_grouping_policy();
        if progress_scope_changed {
            self.refresh_progress_scope_ui();
            self.apply_episode_rows();
            self.apply_season_cards();
            self.request_progress_projection();
            release_reminders::cancel_profile_notifications(profiles::ProfileStore::capture().id());
        }
        self.invalidate_home_pending_logo();
        if !applying() {
            self.player.update_playback_defaults(&settings);
            self.refresh_effective_speed();
            self.refresh_subtitle_style();
            notify_settings(&settings);
        }
        self.apply_theme(&settings);
        self.apply_animations(&settings);
        self.apply_language(&settings);
        self.apply_catalog_labels_to_ui();
        self.refresh_setting_sync();

        // Torrent controls share the same immediate capture and disk debounce.
        let torrent = TorrentSettings {
            enabled: app.get_torrent_enabled(),
            dir: app.get_torrent_dir().to_string(),
            max_mb: app.get_torrent_max_mb().max(0.0).round() as u64,
            down_limit_kbps: app.get_torrent_down_limit().max(0.0).round() as u32,
            no_cache: app.get_torrent_no_cache(),
            ram_buffer_mb: (app.get_torrent_ram_buffer_mb().max(0.0).round() as u64).clamp(
                nova_config::TORRENT_RAM_MIN_MB,
                nova_config::TORRENT_RAM_MAX_MB,
            ),
        };
        // Observe actual controls before replacing CURRENT; the baseline belongs
        // to this device, independent of profile allocation changes.
        let tracker = {
            let mut slot = self.torrent_edits.lock().unwrap();
            slot.get_or_insert_with(|| {
                Arc::new(Mutex::new(field_edits::SettingsEdits::new(
                    serde_json::to_value(active_torrent_settings()).unwrap(),
                )))
            })
            .clone()
        };
        tracker
            .lock()
            .unwrap()
            .capture(serde_json::to_value(&torrent).unwrap());
        *CURRENT_TORRENT_SETTINGS.lock().unwrap() = torrent.clone();
        sync_torrent_engine(&torrent);
    }

    /// Build the configured Home catalog/genre rows, retaining stale entries
    /// so removed catalogs can still be removed from settings.
    fn home_catalog_choices(&self, home_row: bool) -> Vec<(HomeCatalogSource, HomeCatalogRow)> {
        let state = self.shared.lock().unwrap();
        let sources = if home_row {
            state.cache_settings.home_addon_sources(false)
        } else {
            state.cache_settings.home_catalog_sources.clone()
        };
        sources
            .iter()
            .map(|source| {
                let addon = state
                    .installed
                    .iter()
                    .find(|addon| addon.url == source.addon_url);
                let catalog = addon.and_then(|addon| {
                    addon
                        .manifest
                        .catalog_for(&source.type_, &source.catalog_id)
                });
                let available = addon.is_some_and(|addon| addon.available) && catalog.is_some();
                let enabled = available && addon.is_some_and(|addon| addon.enabled);
                (
                    source.clone(),
                    HomeCatalogRow {
                        title: SharedString::from(
                            catalog
                                .map(|catalog| catalog.name.as_str())
                                .unwrap_or(&source.catalog_id),
                        ),
                        addon: SharedString::from(
                            addon
                                .map(|addon| addon.label.as_str())
                                .unwrap_or(&source.addon_url),
                        ),
                        media_type: SharedString::from(&source.type_),
                        genre: SharedString::from(&source.genre),
                        available,
                        enabled,
                        builtin: false,
                        visible: true,
                    },
                )
            })
            .collect()
    }

    /// Addable choices come only from addons that can currently serve Home.
    /// Each candidate carries the genre options declared by its manifest.
    fn home_catalog_candidates(&self) -> Vec<(HomeCatalogSource, String, Vec<String>)> {
        let state = self.shared.lock().unwrap();
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for addon in state
            .installed
            .iter()
            .filter(|addon| addon.available && addon.enabled)
        {
            for catalog in &addon.manifest.catalogs {
                let source = HomeCatalogSource {
                    addon_url: addon.url.clone(),
                    type_: catalog.type_.clone(),
                    catalog_id: catalog.id.clone(),
                    genre: String::new(),
                };
                if seen.insert(source.clone()) {
                    candidates.push((
                        source,
                        format!("{} — {} · {}", addon.label, catalog.name, catalog.type_),
                        super::catalog::catalog_genres(catalog),
                    ));
                }
            }
        }
        candidates
    }

    fn home_picker_candidates(&self, home_row: bool) -> Vec<(HomeRowSource, String, Vec<String>)> {
        let mut candidates = Vec::new();
        if home_row {
            let configured = self
                .shared
                .lock()
                .unwrap()
                .cache_settings
                .effective_home_rows();
            for (source, label) in [
                (HomeRowSource::ContinueWatching, "Continue Watching"),
                (HomeRowSource::WatchHistory, "Watch history"),
                (HomeRowSource::NewEpisodes, "New episodes"),
                (HomeRowSource::Upcoming, "Upcoming"),
                (HomeRowSource::BecauseYouWatched, "Because you watched"),
            ] {
                if !configured.iter().any(|row| row.source == source) {
                    candidates.push((
                        source,
                        format!("{} — {}", text::tr("Built-in"), text::tr(label)),
                        Vec::new(),
                    ));
                }
            }
        }
        candidates.extend(
            self.home_catalog_candidates()
                .into_iter()
                .map(|(source, name, genres)| (HomeRowSource::Addon(source), name, genres)),
        );
        candidates
    }

    pub(super) fn apply_home_catalog_rows(&self) {
        if let Some(app) = self.app() {
            let featured = self
                .home_catalog_choices(false)
                .into_iter()
                .map(|(_, row)| row)
                .collect::<Vec<_>>();
            let choices = self.home_catalog_choices(true);
            let configured = self
                .shared
                .lock()
                .unwrap()
                .cache_settings
                .effective_home_rows();
            let home_rows = configured
                .into_iter()
                .map(|entry| match entry.source {
                    HomeRowSource::ContinueWatching
                    | HomeRowSource::WatchHistory
                    | HomeRowSource::NewEpisodes
                    | HomeRowSource::BecauseYouWatched
                    | HomeRowSource::Upcoming => HomeCatalogRow {
                        title: text::tr(if entry.source == HomeRowSource::ContinueWatching {
                            "Continue Watching"
                        } else if entry.source == HomeRowSource::WatchHistory {
                            "Watch history"
                        } else if entry.source == HomeRowSource::NewEpisodes {
                            "New episodes"
                        } else if entry.source == HomeRowSource::BecauseYouWatched {
                            "Because you watched"
                        } else {
                            "Upcoming"
                        })
                        .into(),
                        addon: text::tr("Built-in").into(),
                        available: true,
                        enabled: true,
                        builtin: true,
                        visible: entry.enabled,
                        ..Default::default()
                    },
                    HomeRowSource::Addon(source) => {
                        let mut row = choices
                            .iter()
                            .find(|(choice, _)| choice == &source)
                            .map(|(_, row)| row.clone())
                            .unwrap_or_default();
                        row.visible = entry.enabled;
                        row
                    }
                })
                .collect::<Vec<_>>();
            app.set_home_catalog_rows(Rc::new(VecModel::from(featured)).into());
            if let Some(rows) =
                update_control_rows(app.get_home_row_catalog_rows(), home_rows, |old, new| {
                    old.builtin == new.builtin
                        && old.title == new.title
                        && old.addon == new.addon
                        && old.media_type == new.media_type
                        && old.genre == new.genre
                })
            {
                app.set_home_row_catalog_rows(rows);
            }
        }
    }

    pub(super) fn home_catalog_add_requested(&self) {
        self.home_catalog_picker_requested(0);
    }

    pub(super) fn home_row_catalog_add_requested(&self) {
        self.home_catalog_picker_requested(1);
    }

    fn home_catalog_picker_requested(&self, target: i32) {
        let candidates = self.home_picker_candidates(target == 1);
        if let Some(app) = self.app() {
            app.set_home_catalog_add_target(target);
            let names = candidates
                .iter()
                .map(|(_, name, _)| SharedString::from(name.as_str()))
                .collect::<Vec<_>>();
            let genres = candidates
                .first()
                .map(|(_, _, genres)| genres.as_slice())
                .unwrap_or_default();
            app.set_home_catalog_candidate_names(Rc::new(VecModel::from(names)).into());
            app.set_home_catalog_candidate_index(if candidates.is_empty() { -1 } else { 0 });
            app.set_home_catalog_genre_names(
                Rc::new(VecModel::from(
                    std::iter::once(SharedString::from(text::tr("All genres")))
                        .chain(
                            genres
                                .iter()
                                .map(|genre| SharedString::from(genre.as_str())),
                        )
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
            app.set_home_catalog_genre_index(0);
            app.set_home_catalog_add_error(SharedString::default());
            app.set_home_catalog_add_open(true);
        }
    }

    pub(super) fn home_catalog_candidate_picked(&self, index: i32) {
        let home_row = self
            .app()
            .is_some_and(|app| app.get_home_catalog_add_target() == 1);
        let candidates = self.home_picker_candidates(home_row);
        let Some((_, _, genres)) = usize::try_from(index)
            .ok()
            .and_then(|index| candidates.get(index))
        else {
            return;
        };
        if let Some(app) = self.app() {
            app.set_home_catalog_candidate_index(index);
            app.set_home_catalog_genre_names(
                Rc::new(VecModel::from(
                    std::iter::once(SharedString::from(text::tr("All genres")))
                        .chain(
                            genres
                                .iter()
                                .map(|genre| SharedString::from(genre.as_str())),
                        )
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
            app.set_home_catalog_genre_index(0);
            app.set_home_catalog_add_error(SharedString::default());
        }
    }

    /// Persist a catalog and optional declared genre as one synced setting.
    /// Legacy sources deserialize with an empty genre (all genres).
    pub(super) fn home_catalog_added(&self, candidate_index: i32, genre_index: i32) {
        let home_row = self
            .app()
            .is_some_and(|app| app.get_home_catalog_add_target() == 1);
        let candidates = self.home_picker_candidates(home_row);
        let Some((mut kind, _, genres)) = usize::try_from(candidate_index)
            .ok()
            .and_then(|index| candidates.get(index).cloned())
        else {
            return;
        };
        if genre_index > 0 {
            let Some(genre) = usize::try_from(genre_index - 1)
                .ok()
                .and_then(|index| genres.get(index))
            else {
                return;
            };
            let HomeRowSource::Addon(source) = &mut kind else {
                return;
            };
            source.genre = genre.clone();
        } else if genre_index < 0 {
            return;
        }

        if home_row {
            let mut rows = self
                .shared
                .lock()
                .unwrap()
                .cache_settings
                .effective_home_rows();
            if rows.iter().any(|row| row.source == kind) {
                if let Some(app) = self.app() {
                    app.set_home_catalog_add_error(
                        text::tr("This catalog and genre are already added.").into(),
                    );
                }
                return;
            }
            rows.push(HomeRow {
                source: kind,
                enabled: true,
            });
            self.save_home_rows(rows);
            if let Some(app) = self.app() {
                app.set_home_catalog_add_open(false);
            }
            return;
        }
        let HomeRowSource::Addon(source) = kind else {
            return;
        };
        let (settings, duplicate) = {
            let mut state = self.shared.lock().unwrap();
            let selected = &mut state.cache_settings.home_catalog_sources;
            let duplicate = selected.contains(&source);
            if !duplicate {
                selected.push(source);
            }
            (state.cache_settings.clone(), duplicate)
        };
        if duplicate {
            if let Some(app) = self.app() {
                app.set_home_catalog_add_error(SharedString::from(text::tr(
                    "This catalog and genre are already added.",
                )));
            }
            return;
        }
        set_active_cache_settings(settings.clone());
        write_settings(&settings);
        self.apply_home_catalog_rows();
        self.invalidate_home_showcase();
        self.refresh_home_showcase();
        if let Some(app) = self.app() {
            app.set_home_catalog_add_open(false);
            app.set_persistence_failed(storage::last_error().is_some());
        }
    }

    pub(super) fn home_catalog_removed(&self, index: usize) {
        let choices = self.home_catalog_choices(false);
        let Some((source, _)) = choices.get(index) else {
            return;
        };
        let source = source.clone();
        let settings = {
            let mut state = self.shared.lock().unwrap();
            state
                .cache_settings
                .home_catalog_sources
                .retain(|saved| saved != &source);
            state.cache_settings.clone()
        };
        set_active_cache_settings(settings.clone());
        write_settings(&settings);
        self.apply_home_catalog_rows();
        self.invalidate_home_showcase();
        if let Some(app) = self.app() {
            app.set_persistence_failed(storage::last_error().is_some());
        }
    }

    fn save_home_rows(&self, rows: Vec<HomeRow>) {
        allow_setting_field("home_rows");
        allow_setting_field("home_recommendations_migrated");
        let settings = {
            let mut state = self.shared.lock().unwrap();
            state.cache_settings.set_home_rows(rows);
            state.cache_settings.clone()
        };
        set_active_cache_settings(settings.clone());
        write_settings(&settings);
        if !applying() {
            notify_setting_choice("home_rows", &settings);
        }
        self.settings_to_ui();
        self.invalidate_home_catalog_rows();
        self.apply_home_to_ui();
    }

    pub(super) fn home_row_catalog_removed(&self, index: usize) {
        self.home_row_catalog_action(index, 3);
    }

    /// One action vocabulary for built-in and addon rows: visibility, up,
    /// down, remove. Bounds checks also cover stale callbacks after a sync.
    pub(super) fn home_row_catalog_action(&self, index: usize, action: i32) {
        let mut rows = self
            .shared
            .lock()
            .unwrap()
            .cache_settings
            .effective_home_rows();
        if index >= rows.len() {
            return;
        }
        match action {
            0 => rows[index].enabled = !rows[index].enabled,
            1 if index > 0 => rows.swap(index, index - 1),
            2 if index + 1 < rows.len() => rows.swap(index, index + 1),
            3 => {
                rows.remove(index);
            }
            _ => return,
        }
        self.save_home_rows(rows);
    }

    /// Persist current memory, never stale controls captured by a timer.
    pub(super) fn persist_settings(&self) {
        SETTINGS_SAVE_PENDING.store(false, Ordering::Release);
        let settings = self.shared.lock().unwrap().cache_settings.clone();
        write_settings(&settings);
        self.persist_torrent_edits(&active_torrent_settings());
    }

    /// The 600 ms autosave debounce would otherwise drop an edit made just
    /// before the event loop exits (desktop close, Android teardown).
    pub(super) fn flush_pending_settings(&self) {
        if SETTINGS_SAVE_PENDING.swap(false, Ordering::AcqRel) {
            self.persist_settings();
        }
    }

    pub(super) fn save_settings(&self) {
        self.capture_settings();
        self.persist_settings();
    }

    /// Snapshot after immediate capture; job ownership outlives the Settings page.
    pub(super) fn reencode_now(&self) {
        let Some(guard) = MaintenanceGuard::try_acquire() else {
            return;
        };
        self.save_settings();
        let settings = self.shared.lock().unwrap().cache_settings.clone();
        if !settings.cache_images {
            return;
        }
        CACHE_CANCEL.store(false, std::sync::atomic::Ordering::Release);
        if let Some(app) = self.app() {
            app.set_cache_busy(true);
            app.set_cache_rewriting(true);
            app.set_cache_processed(0);
            app.set_cache_total(0);
            app.set_cache_status(text::cache_rewrite_status(0, 0, 0, 0, 0, false, false).into());
        }
        let bridge = self.clone();
        thread::spawn(move || {
            let mut last_update = std::time::Instant::now() - Duration::from_secs(1);
            let result = guard.rewrite(&poster_cache_dir(), &settings, &CACHE_CANCEL, |p| {
                if p.processed != p.total && last_update.elapsed() < Duration::from_millis(100) {
                    return;
                }
                last_update = std::time::Instant::now();
                let bridge = bridge.clone();
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    if let Some(app) = bridge.app() {
                        app.set_cache_processed(p.processed as i32);
                        app.set_cache_total(p.total as i32);
                        app.set_cache_status(
                            text::cache_rewrite_status(
                                p.processed,
                                p.total,
                                p.converted,
                                p.skipped,
                                p.failed,
                                p.cancelled,
                                false,
                            )
                            .into(),
                        );
                    }
                });
            });
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if let Some(app) = bridge.app() {
                    app.set_cache_busy(false);
                    app.set_cache_rewriting(false);
                    app.set_cache_processed(result.processed as i32);
                    app.set_cache_total(result.total as i32);
                    app.set_cache_status(
                        text::cache_rewrite_status(
                            result.processed,
                            result.total,
                            result.converted,
                            result.skipped,
                            result.failed,
                            result.cancelled,
                            true,
                        )
                        .into(),
                    );
                }
                bridge.refresh_cache_disk_usage();
                // Keep the job gate until its final UI state is applied, so
                // a newly started job cannot be overwritten by this callback.
                drop(guard);
            });
        });
    }

    pub(super) fn clear_image_cache(&self) {
        let Some(guard) = MaintenanceGuard::try_acquire() else {
            return;
        };
        if let Some(app) = self.app() {
            app.set_cache_busy(true);
        }
        let bridge = self.clone();
        thread::spawn(move || {
            let _ = guard.clear(&poster_cache_dir());
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if let Some(app) = bridge.app() {
                    app.set_cache_busy(false);
                    app.set_cache_status(SharedString::default());
                }
                bridge.refresh_cache_disk_usage();
                // Keep the job gate until its final UI state is applied, so
                // a newly started job cannot be overwritten by this callback.
                drop(guard);
            });
        });
    }

    pub(super) fn modal_closed(&self) {
        self.player.release_window_transition();
        self.cancel_season_download();
        self.remote_disconnect();
        self.cancel_pending_for_navigation();
        if self.app().is_some_and(|app| app.get_tracking_open()) {
            self.tracking_close();
        }
        // Snapshot position first (backing out + reopening restores it).
        self.save_detail_snapshot();
        {
            let mut state = self.shared.lock().unwrap();
            state.modal_item = None;
            state.catalog_detail.clear();
            state.related_detail_history.clear();
            state.streams.clear();
            state.stream_all.clear();
            state.stream_addons.clear();
            state.stream_pending.clear();
            state.stream_warnings.clear();
            state.stream_filter = 0;
        }
        self.publish_catalog_detail_scope();
        if let Some(app) = self.app() {
            (*app)
                .global::<nova_ui_shared::DetailContent>()
                .set_restoring_navigation(false);
            app.set_modal_episodes(false);
            app.set_stream_selector_open(false);
            app.set_detail_episode_reveal_request(0);
            app.set_detail_is_movie(false);
            app.set_detail_deep_stream(false);
            app.set_episode_context(SharedString::default());
            app.set_season_names(Rc::new(VecModel::<SharedString>::from(vec![])).into());
            app.set_season_combo_idx(-1);
            app.set_season_cards(Rc::new(VecModel::<SeasonCard>::from(vec![])).into());
            app.set_episode_rows(Rc::new(VecModel::<EpisodeRow>::from(vec![])).into());
            app.set_categories_modal(false);
            app.set_library_duplicates_open(false);
            app.set_library_duplicates(Rc::new(VecModel::<MediaCard>::from(vec![])).into());
            app.set_library_duplicate_selection(-1);
            app.set_selected_category_count(0);
            app.set_detail_tab(0);
            app.set_episode_filter(SharedString::default());
            Bridge::publish_detail_backdrop(&app, None);
            app.set_selected_details(Default::default());
            app.set_selected_description(SharedString::default());
            app.set_selected_genre_list(Rc::new(VecModel::from(vec![])).into());
        }
    }
}

/// Card/Button style and Compact, plus the radii and spacing the theme reads.
/// Older settings migrate here from their free radii (`CacheSettings::card_style`).
/// Publish the Detail background choice to the page (Reduce effects still
/// turns it off there, in `detail.slint`).
fn apply_detail_background(app: &nova_ui::AppWindow, settings: &nova_config::CacheSettings) {
    app.set_detail_background(settings.detail_background.index());
    app.set_detail_background_scroll(settings.detail_background_scroll.index());
    let content = (**app).global::<nova_ui_shared::DetailContent>();
    content.set_background_blurred(
        settings.detail_background == nova_config::DetailBackground::Blurred,
    );
    content.set_background_parallax(
        settings.detail_background_scroll == nova_config::DetailBackgroundScroll::Parallax,
    );
    // Turned on with a title already open: feather the current backdrop now
    // rather than waiting for the next one.
    Bridge::sync_feathered_backdrop(app);
}

fn apply_shape_styles(app: &nova_ui::AppWindow, settings: &nova_config::CacheSettings) {
    let card = settings.card_style();
    let button = settings.button_style();
    app.set_card_style_index(card.index());
    app.set_button_style_index(button.index());
    app.set_compact_cards(settings.compact_cards);
    app.set_card_corner_radius(card.radius() as f32);
    app.set_button_corner_radius(button.radius() as f32);
    app.set_card_spacing(settings.card_gap() as f32);
}

/// Peer connections per torrent on an Android TV device (librqbit's default
/// is 128). Enough for a full-speed stream from a healthy swarm.
const TV_TORRENT_PEERS: usize = 40;

/// Logical width of the TV interface on every screen (720p, 1080p and 4K).
#[cfg(all(target_os = "android", feature = "android"))]
const TV_CANVAS_WIDTH: f32 = 1920.0;

/// Publish startup and live choices through the same path. Remotes need a
/// visible initial focus marker before the first directional event arrives.
fn apply_interface_mode(app: &nova_ui::AppWindow, mode: nova_config::InterfaceMode) {
    // The device, not the chosen layout: a phone in TV layout keeps its CPU.
    // Set before the engine starts (after the first frame).
    crate::torrent::set_disk_peer_limit(interface_is_television().then_some(TV_TORRENT_PEERS));
    let tv = mode.is_tv(interface_is_television());
    app.global::<nova_ui::InterfaceStyle>().set_tv(tv);
    // TV layouts are drawn for 1920 x 1080. Android TV reports a density that
    // leaves only 960 x 540, which would show everything at twice its size.
    #[cfg(all(target_os = "android", feature = "android"))]
    if let Err(error) =
        i_slint_backend_android_activity::set_logical_long_side(tv.then_some(TV_CANVAS_WIDTH))
    {
        tracing::warn!("could not set the TV canvas size: {error}");
    }
    super::home::set_home_tv_layout(tv);
    app.set_touch_menus(cfg!(target_os = "android") && !tv);
    if tv {
        app.set_kb_active(true);
        app.global::<nova_ui::SettingsStyle>()
            .set_keyboard_mode(true);
    }
}

/// Android's device mode is queried once per process. Manual mode works on every platform.
fn interface_is_television() -> bool {
    #[cfg(target_os = "android")]
    {
        static TELEVISION: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *TELEVISION.get_or_init(|| {
            super::android_bg::with_app_context(|env, raw| {
                use jni::objects::{JObject, JValue};
                // SAFETY: `raw` is the Application Context global reference
                // that nova-android keeps alive for the whole call.
                let context = unsafe { JObject::from_raw(raw) };
                let detection = (|| {
                    let name = env.new_string("uimode")?;
                    let service = env
                        .call_method(
                            &context,
                            "getSystemService",
                            "(Ljava/lang/String;)Ljava/lang/Object;",
                            &[JValue::Object(&name)],
                        )?
                        .l()?;
                    if service.is_null() {
                        return Ok(false);
                    }
                    let mode = env
                        .call_method(&service, "getCurrentModeType", "()I", &[])?
                        .i()?;
                    Ok(mode == 4) // Configuration.UI_MODE_TYPE_TELEVISION
                })();
                // A failed service lookup must not poison subsequent JNI calls.
                if detection.is_err() {
                    let _ = env.exception_clear();
                }
                detection
            })
            .unwrap_or(false)
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// App-wide cache settings (also mirrored in the settings page).
pub(crate) fn read_settings() -> CacheSettings {
    match read_json_result::<serde_json::Value>("settings") {
        Ok(None) => CacheSettings::default(),
        Ok(Some(value)) => recover_settings(value).unwrap_or_else(|| {
            block_unreadable("settings");
            storage::report(storage::Error::new(
                storage::ErrorKind::Schema,
                "unreadable settings object retained",
            ));
            CacheSettings::default()
        }),
        Err(e) => {
            block_unreadable("settings");
            storage::report(e);
            CacheSettings::default()
        }
    }
}
pub(crate) fn write_settings(settings: &CacheSettings) {
    // Library grouping, Home and refreshes read user statuses from here.
    nova_config::custom_statuses::publish(&settings.categories, &settings.status_categories);
    if !applying()
        && let Some(captured) = capture_local_settings(settings)
    {
        if let Err(error) =
            captured.save::<CacheSettings>(&profiles::ProfileStore::capture(), "settings")
        {
            io::record_write_failure(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
        return;
    }
    write_json("settings", settings);
    if !applying() {
        notify_settings(settings);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn explicit_effective_language_choice_replaces_future_record_and_retains_other_future_fields() {
        crate::app::profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::explicit_effective_language_choice_replaces_future_record_and_retains_other_future_fields"
            ),
            |fixture| {
                use super::*;
                fixture.stop_actors();
                let bridge = &fixture.bridge;
                let id = profiles::create("Future settings").unwrap();
                let owner = profiles::ProfileStore::for_profile(&id);
                let mut raw = serde_json::to_value(CacheSettings::default()).unwrap();
                raw["language"] = "future-language".into();
                raw["background_style"] = "future-style".into();
                raw["future_schema"] = serde_json::json!({"version":7});
                owner.write("settings", &raw.to_string()).unwrap();
                bridge.switch_profile(&id);
                bridge.wait_profile_activation();
                assert_eq!(profiles::active_context().id, id);
                let app = bridge.app().unwrap();
                let _schedule = bridge.wire_settings_autosave();
                assert_eq!(
                    app.get_language_index(),
                    nova_config::Language::English.index()
                );
                let handle = nova_sync::local_store().unwrap();
                assert_eq!(
                    handle
                        .lock()
                        .unwrap()
                        .record(&owner.domain(DOMAIN_SETTINGS), "language")
                        .unwrap()
                        .value
                        .as_deref(),
                    Some("\"future-language\"")
                );
                // Choosing the already displayed fallback is an explicit edit.
                app.invoke_settings_edited("language".into());
                bridge.persist_settings();
                let saved: serde_json::Value =
                    serde_json::from_str(&owner.read("settings").unwrap().unwrap()).unwrap();
                assert_eq!(
                    saved["language"],
                    serde_json::to_value(nova_config::Language::English).unwrap()
                );
                assert_eq!(saved["background_style"], "future-style");
                assert_eq!(saved["future_schema"], raw["future_schema"]);
                assert_eq!(
                    handle
                        .lock()
                        .unwrap()
                        .record(&owner.domain(DOMAIN_SETTINGS), "language")
                        .unwrap()
                        .value
                        .as_ref()
                        .unwrap(),
                    &serde_json::to_string(&nova_config::Language::English).unwrap()
                );
            },
        );
    }

    /// Pre-fix behaviour: player pickers fired the field-less `save_settings`
    /// callback, which keeps a protected raw synced value.
    #[test]
    fn field_less_save_keeps_future_episode_start_record() {
        crate::app::profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::field_less_save_keeps_future_episode_start_record"
            ),
            |fixture| {
                use super::*;
                fixture.stop_actors();
                let bridge = &fixture.bridge;
                let id = profiles::create("Future player").unwrap();
                let owner = profiles::ProfileStore::for_profile(&id);
                let mut raw = serde_json::to_value(CacheSettings::default()).unwrap();
                raw["episode_start_behavior"] = "future-start".into();
                owner.write("settings", &raw.to_string()).unwrap();
                bridge.switch_profile(&id);
                bridge.wait_profile_activation();
                let app = bridge.app().unwrap();
                let _schedule = bridge.wire_settings_autosave();
                app.set_episode_start_index(1);
                app.invoke_save_settings();
                bridge.persist_settings();
                let saved: serde_json::Value =
                    serde_json::from_str(&owner.read("settings").unwrap().unwrap()).unwrap();
                // This is why the Slint pickers must report their field.
                assert_eq!(saved["episode_start_behavior"], "future-start");
            },
        );
    }

    #[test]
    fn explicit_player_choice_replaces_future_episode_start_record() {
        crate::app::profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::explicit_player_choice_replaces_future_episode_start_record"
            ),
            |fixture| {
                use super::*;
                fixture.stop_actors();
                let bridge = &fixture.bridge;
                let id = profiles::create("Future player").unwrap();
                let owner = profiles::ProfileStore::for_profile(&id);
                let mut raw = serde_json::to_value(CacheSettings::default()).unwrap();
                raw["episode_start_behavior"] = "future-start".into();
                owner.write("settings", &raw.to_string()).unwrap();
                bridge.switch_profile(&id);
                bridge.wait_profile_activation();
                let app = bridge.app().unwrap();
                let _schedule = bridge.wire_settings_autosave();
                app.set_episode_start_index(1);
                app.invoke_settings_edited("episode_start_behavior".into());
                bridge.persist_settings();
                let saved: serde_json::Value =
                    serde_json::from_str(&owner.read("settings").unwrap().unwrap()).unwrap();
                assert_ne!(saved["episode_start_behavior"], "future-start");
            },
        );
    }

    #[test]
    fn pending_autosave_is_flushed_on_shutdown() {
        crate::app::profile_actions_tests::isolated(
            concat!(module_path!(), "::pending_autosave_is_flushed_on_shutdown"),
            |fixture| {
                use super::*;
                fixture.stop_actors();
                let bridge = &fixture.bridge;
                let owner = profiles::ProfileStore::capture();
                let app = bridge.app().unwrap();
                let _schedule = bridge.wire_settings_autosave();
                app.set_torrent_max_mb(4096.0);
                app.invoke_save_settings();
                // The 600 ms debounce has not fired yet.
                let stored = |owner: &profiles::ProfileStore| {
                    owner
                        .read(TORRENT_SETTINGS_KEY)
                        .unwrap()
                        .and_then(|raw| serde_json::from_str::<TorrentSettings>(&raw).ok())
                        .map(|t| t.max_mb)
                };
                assert_ne!(stored(&owner), Some(4096));
                bridge.flush_pending_settings();
                assert_eq!(stored(&owner), Some(4096));
            },
        );
    }

    #[test]
    fn ui_remirror_keeps_local_edits_and_unedited_committed_category_order() {
        crate::app::profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::ui_remirror_keeps_local_edits_and_unedited_committed_category_order"
            ),
            |fixture| {
                fixture.stop_actors();
                let bridge = &fixture.bridge;
                let owner = super::profiles::ProfileStore::capture();
                {
                    let mut state = bridge.shared.lock().unwrap();
                    state.cache_settings.playback_speed = 1.25;
                    state.cache_settings.categories = vec!["zeta".into(), "alpha".into()];
                }
                bridge.settings_to_ui();
                bridge.persist_settings();
                let saved: super::CacheSettings =
                    serde_json::from_str(&owner.read("settings").unwrap().unwrap()).unwrap();
                assert_eq!(saved.playback_speed, 1.25);
                assert_eq!(saved.categories, vec!["zeta", "alpha"]);
                // A remote commit is ahead of its UI receipt. An unrelated
                // local edit must keep that raw membership and order exactly.
                let mut remote = saved;
                remote.categories = vec!["zeta".into(), "remote".into(), "alpha".into()];
                owner
                    .persist_snapshot("settings", &serde_json::to_string(&remote).unwrap(), false)
                    .unwrap();
                bridge.shared.lock().unwrap().cache_settings.playback_speed = 1.5;
                bridge.settings_to_ui();
                bridge.persist_settings();
                let saved: super::CacheSettings =
                    serde_json::from_str(&owner.read("settings").unwrap().unwrap()).unwrap();
                assert_eq!(saved.playback_speed, 1.5);
                assert_eq!(saved.categories, remote.categories);
            },
        );
    }

    #[test]
    fn addon_switch_animates_across_row_publications() {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;

        i_slint_backend_testing::init_integration_test_with_mock_time();
        let app = crate::AppWindow::new().unwrap();
        app.global::<crate::Anim>().set_enabled(true);
        app.global::<crate::Anim>().set_hover(false);
        app.global::<crate::Anim>().set_transitions(false);
        app.set_show_home(false);
        app.set_show_settings(true);
        app.set_settings_selected_id(0);
        app.set_settings_detail_open(true);
        app.set_cinemeta_installed(true);
        let row = crate::AddonRow {
            label: "Motion addon".into(),
            url: "https://example.com/manifest.json".into(),
            ..Default::default()
        };
        app.set_addon_rows(Rc::new(VecModel::from(vec![row.clone()])).into());
        app.window().set_size(slint::PhysicalSize::new(1280, 1600));
        app.show().unwrap();
        let knob_x = || {
            ElementHandle::find_by_element_id(&app, "ToggleSwitch::knob")
                .next()
                .expect("installed addon switch thumb")
                .absolute_position()
                .x
        };
        let advance = |millis| {
            for _ in 0..millis {
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
                let _ = knob_x();
            }
        };
        let _ = knob_x();
        advance(200);
        for enabled in [true, false] {
            let start = knob_x();
            let mut next = row.clone();
            next.enabled = enabled;
            // Exercise the publisher used after toggles and background logo
            // completions, while the real compiled addon delegate is mounted.
            if let Some(rows) =
                super::update_control_rows(app.get_addon_rows(), vec![next], |old, new| {
                    old.url == new.url
                })
            {
                app.set_addon_rows(rows);
            }
            let _ = knob_x();
            advance(45);
            let middle = knob_x();
            advance(200);
            let end = knob_x();
            assert!(
                if enabled {
                    start < middle && middle < end
                } else {
                    start > middle && middle > end
                },
                "enabled={enabled}: thumb must interpolate: {start} -> {middle} -> {end}"
            );
        }
        // A different addon must get a fresh delegate even at the same index.
        let mut replacement = row;
        replacement.url = "https://other.example/manifest.json".into();
        assert!(
            super::update_control_rows(app.get_addon_rows(), vec![replacement], |old, new| old.url
                == new.url,)
            .is_some()
        );
    }

    #[test]
    fn disk_usage_requests_coalesce_and_reject_old_results() {
        let mut scan = super::DiskUsageScan::default();
        let first = scan.request("old-cache".into()).unwrap();
        assert!(scan.request("intermediate-cache".into()).is_none());
        assert!(scan.request("new-cache".into()).is_none());
        assert_ne!(first.0, scan.generation);
        let latest = scan.next().unwrap();
        assert_eq!(latest.1, std::path::PathBuf::from("new-cache"));
        assert_eq!(latest.0, scan.generation);
        assert!(scan.next().is_none());
        assert!(scan.request("cleared-cache".into()).is_some());
        assert_ne!(latest.0, scan.generation);
    }

    use super::*;

    #[test]
    fn unreadable_override_policy_does_not_fall_back_to_shared_publication() {
        assert!(recover_settings(serde_json::json!({"sync_overrides": []})).is_none());
        assert!(recover_settings(serde_json::json!({"sync_overrides": "invalid"})).is_none());
    }

    #[test]
    fn settings_recovery_preserves_image_resolution_migration_precedence() {
        let migrated = recover_settings(serde_json::json!({"downscale": true})).unwrap();
        assert_eq!(migrated.player_episode_backdrop_max_side, Some(1024));
        let explicit_original = recover_settings(serde_json::json!({
            "downscale": true,
            "player_episode_backdrop_max_side": null
        }))
        .unwrap();
        assert_eq!(explicit_original.player_episode_backdrop_max_side, None);
        let explicit_value = recover_settings(serde_json::json!({
            "downscale": true,
            "player_episode_backdrop_max_side": 720
        }))
        .unwrap();
        assert_eq!(explicit_value.player_episode_backdrop_max_side, Some(720));
        let legacy = recover_settings(
            serde_json::json!({"true_black":true,"sync_overrides":{"true_black":false}}),
        )
        .unwrap();
        assert_eq!(
            legacy.background_style,
            nova_config::BackgroundStyle::TrueBlack
        );
        assert_eq!(
            legacy.sync_overrides["background_style"],
            serde_json::json!("default")
        );
        let explicit = recover_settings(
            serde_json::json!({"true_black":true,"background_style":"accent_tinted"}),
        )
        .unwrap();
        assert_eq!(
            explicit.background_style,
            nova_config::BackgroundStyle::AccentTinted
        );
    }

    #[test]
    fn autosave_survives_navigation_and_preserves_current_memory() {
        // Storage and Slint initialize once per process. Isolate this test
        // from unit tests that intentionally run with an uninitialized KV
        // backend, and close redb before removing its files (also on Windows).
        const TEST_DIR: &str = "NOVA_SETTINGS_AUTOSAVE_TEST_DIR";
        let Some(root) = std::env::var_os(TEST_DIR) else {
            let root = std::env::temp_dir().join(format!(
                "nova-settings-test-{}-{}",
                std::process::id(),
                nova_config::now_ms()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(TEST_DIR, &root)
                .args([
                    "--exact",
                    "app::settings::tests::autosave_survives_navigation_and_preserves_current_memory",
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
        app.window().set_size(slint::PhysicalSize::new(360, 800));
        app.window().show().unwrap();
        let player = crate::player::Player::setup(&app);
        let downloads = DownloadCoordinator::new(root.join("downloads"));
        #[cfg(feature = "desktop")]
        let bridge = {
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
        let schedule = bridge.wire_settings_autosave();
        bridge.sync_seed();
        bridge.seed_playback_default_settings();
        let owner = nova_sync::local_store().unwrap();
        assert!(
            owner.lock().unwrap().records(DOMAIN_SETTINGS).is_empty(),
            "untouched defaults must not be published on first sync"
        );
        {
            let mut store = owner.lock().unwrap();
            let version = nova_sync::Version::new(nova_config::now_ms(), 0, 999, false);
            store.apply(
                DOMAIN_SETTINGS,
                "discover_min_cols",
                nova_sync::Record {
                    value: Some("5".into()),
                    version,
                },
            );
            store.apply(
                DOMAIN_LIBRARY,
                &library::library_key("movie", "startup-remote"),
                nova_sync::Record {
                    value: Some(
                        serde_json::json!({
                            "id": "startup-remote", "type_": "movie", "name": "Headless addition",
                            "added_at_secs": 1
                        })
                        .to_string(),
                    ),
                    version,
                },
            );
            store.save().unwrap();
        }
        assert_eq!(
            owner.lock().unwrap().pending_domains(),
            vec![DOMAIN_LIBRARY, DOMAIN_SETTINGS]
        );
        assert_eq!(app.get_library().row_count(), 0);
        bridge.restore_sync_projection();
        assert_eq!(
            bridge.shared.lock().unwrap().entries[0].id,
            "startup-remote"
        );
        assert_eq!(read_persisted_library()[0].id, "startup-remote");
        assert_eq!(
            app.get_library().row_count(),
            0,
            "startup replay must defer model construction"
        );
        bridge.apply_library_to_ui();
        bridge.settings_to_ui();
        assert_eq!(app.get_library().row_count(), 1);
        assert!(owner.lock().unwrap().pending_domains().is_empty());
        // A subsequent no-op replay must keep the already published models.
        bridge.replay_sync_projection();
        bridge.wait_sync_projection();
        assert_eq!(
            bridge
                .shared
                .lock()
                .unwrap()
                .cache_settings
                .discover_min_cols,
            5
        );
        app.invoke_settings_edited("discover_catalog_addon_names".into());
        assert_eq!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "discover_catalog_addon_names")
                .unwrap()
                .value
                .as_deref(),
            Some("true"),
            "explicitly choosing the default still records intent"
        );
        bridge.settings_to_ui();
        bridge.torrent_settings_to_ui();
        bridge.persist_settings();
        app.set_show_chapters(false);
        app.invoke_settings_edited("show_chapters".into());
        bridge.persist_settings();
        assert!(!read_settings().show_chapters);
        app.set_show_chapters(true);
        bridge.settings_to_ui();
        assert!(!app.get_show_chapters());
        assert_eq!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "show_chapters")
                .unwrap()
                .value
                .as_deref(),
            Some("false")
        );
        // Both playing OSD and Settings use this permanent shared callback.
        // It must save locally even when no Settings component initiated it.
        let listening = app.global::<nova_ui::SettingsBridge>();
        for index in 0..3 {
            listening.invoke_listening_set(index, true);
        }
        bridge.persist_settings();
        let saved = read_settings();
        assert!(saved.dialogue_boost && saved.loudness_normalization && saved.night_mode);
        app.set_dialogue_boost(false);
        app.set_loudness_normalization(false);
        app.set_night_mode(false);
        bridge.settings_to_ui();
        assert!(
            app.get_dialogue_boost() && app.get_loudness_normalization() && app.get_night_mode()
        );
        for field in ["dialogue_boost", "loudness_normalization", "night_mode"] {
            assert!(
                owner
                    .lock()
                    .unwrap()
                    .record(DOMAIN_SETTINGS, field)
                    .is_none()
            );
        }
        app.set_auto_retry_streams(true);
        app.invoke_settings_edited("auto_retry_streams".into());
        bridge.persist_settings();
        assert!(read_settings().auto_retry_streams);
        app.set_auto_retry_streams(false);
        bridge.settings_to_ui();
        assert!(app.get_auto_retry_streams());
        assert!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "auto_retry_streams")
                .is_none()
        );
        app.set_tmdb_api_key(" 0123456789abcdef0123456789abcdef ".into());
        app.invoke_settings_edited("tmdb_api_key".into());
        bridge.persist_settings();
        assert_eq!(
            read_settings().tmdb_api_key,
            "0123456789abcdef0123456789abcdef"
        );
        app.set_tmdb_api_key("".into());
        bridge.settings_to_ui();
        assert_eq!(app.get_tmdb_api_key(), "0123456789abcdef0123456789abcdef");
        assert_eq!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "tmdb_api_key")
                .unwrap()
                .value
                .as_deref(),
            Some("\"0123456789abcdef0123456789abcdef\"")
        );
        app.set_tmdb_api_key("".into());
        app.invoke_settings_edited("tmdb_api_key".into());
        app.set_desktop_hwdec_index(2);
        app.set_android_pip_enabled(false);
        app.invoke_settings_edited("android_pip_enabled".into());
        app.set_android_auto_rotate(false);
        app.invoke_settings_edited("android_auto_rotate".into());
        bridge.persist_settings();
        assert!(!read_settings().android_pip_enabled);
        assert!(!read_settings().android_auto_rotate);
        app.set_android_pip_enabled(true);
        app.set_android_auto_rotate(true);
        bridge.settings_to_ui();
        assert!(!app.get_android_pip_enabled());
        assert!(!app.get_android_auto_rotate());
        assert!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "android_auto_rotate")
                .is_none()
        );
        assert!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "android_pip_enabled")
                .is_none(),
            "the Android PiP preference stays on this device"
        );
        app.invoke_settings_edited("desktop_hwdec".into());
        bridge.persist_settings();
        assert_eq!(read_settings().desktop_hwdec, nova_config::DesktopHwdec::Sw);
        app.set_desktop_hwdec_index(0);
        bridge.settings_to_ui();
        assert_eq!(app.get_desktop_hwdec_index(), 2);
        assert!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "desktop_hwdec")
                .is_none()
        );
        app.set_true_black(true);
        app.invoke_settings_edited("true_black".into());
        assert!(app.global::<crate::Theme>().get_true_black());
        assert_eq!(
            app.global::<crate::Theme>().get_current().artwork_canvas,
            slint::Color::from_rgb_u8(0, 0, 0)
        );
        bridge.persist_settings();
        assert_eq!(
            read_settings().background_style,
            nova_config::BackgroundStyle::TrueBlack
        );
        assert_eq!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "background_style")
                .unwrap()
                .value
                .as_deref(),
            Some("\"true_black\""),
            "theme edits publish a synced preference"
        );
        app.set_true_black(false);
        bridge.settings_to_ui();
        assert!(app.get_true_black(), "stored theme is restored on reload");
        app.set_accent_color(1);
        app.invoke_settings_edited("accent_color".into());
        assert_eq!(
            app.global::<crate::Theme>().get_current().accent,
            slint::Color::from_rgb_u8(255, 139, 53)
        );
        assert!(app.global::<crate::Theme>().get_true_black());
        bridge.persist_settings();
        assert_eq!(
            read_settings().accent_color,
            nova_config::AccentColor::Orange
        );
        assert_eq!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "accent_color")
                .unwrap()
                .value
                .as_deref(),
            Some("\"orange\"")
        );
        app.set_accent_color(0);
        bridge.settings_to_ui();
        assert_eq!(app.get_accent_color(), 1);
        app.set_card_style_index(2);
        app.invoke_settings_edited("card_style".into());
        app.set_button_style_index(1);
        app.invoke_settings_edited("button_style".into());
        app.set_transparent_navbar(true);
        app.invoke_settings_edited("transparent_navbar".into());
        app.set_compact_cards(true);
        app.invoke_settings_edited("compact_cards".into());
        bridge.persist_settings();
        assert_eq!(read_settings().card_style(), nova_config::CardStyle::Square);
        assert_eq!(
            read_settings().button_style(),
            nova_config::ButtonStyle::Rounded
        );
        assert!(read_settings().compact_cards);
        assert!(read_settings().transparent_navbar);
        for (field, value) in [
            ("card_style", "\"square\""),
            ("button_style", "\"rounded\""),
            ("compact_cards", "true"),
            ("transparent_navbar", "true"),
        ] {
            assert_eq!(
                owner
                    .lock()
                    .unwrap()
                    .record(DOMAIN_SETTINGS, field)
                    .unwrap()
                    .value
                    .as_deref(),
                Some(value),
                "card geometry is a synced theme preference"
            );
        }
        app.set_card_style_index(0);
        app.set_button_style_index(0);
        app.set_compact_cards(false);
        app.set_card_corner_radius(24.0);
        app.set_button_corner_radius(0.0);
        app.set_card_spacing(0.0);
        app.set_transparent_navbar(false);
        bridge.settings_to_ui();
        assert_eq!(app.get_card_style_index(), 2);
        assert_eq!(app.get_button_style_index(), 1);
        assert!(app.get_compact_cards());
        assert_eq!(app.get_card_corner_radius(), 0.0);
        assert_eq!(app.get_button_corner_radius(), 8.0);
        assert_eq!(app.get_card_spacing(), 4.0);
        assert!(app.get_transparent_navbar());
        assert!(app.global::<crate::Theme>().get_transparent_navbar());
        assert_eq!(app.global::<crate::Theme>().get_card_corner_radius(), 0.0);
        assert_eq!(app.global::<crate::Theme>().get_button_corner_radius(), 8.0);
        assert_eq!(app.global::<crate::Theme>().get_card_spacing(), 4.0);
        // A local override leaves the shared record and its clock unchanged,
        // including when another member of the coupled cache group is edited.
        app.set_cache_quality(80.0);
        app.invoke_settings_edited("quality".into());
        let shared_before = owner
            .lock()
            .unwrap()
            .record(DOMAIN_SETTINGS, "cache")
            .unwrap()
            .clone();
        bridge.set_setting_override("quality", true);
        app.set_cache_quality(95.0);
        app.invoke_settings_edited("quality".into());
        bridge.persist_settings();
        assert_eq!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "cache")
                .unwrap(),
            &shared_before
        );
        assert_eq!(read_settings().quality, 95);
        assert!(read_settings().sync_overrides.contains_key("quality"));
        {
            let mut store = owner.lock().unwrap();
            store.apply(
                DOMAIN_SETTINGS,
                "cache",
                nova_sync::Record {
                    value: Some(
                        r#"{"quality":60,"format":"webp","detail_poster_max_side":720}"#.into(),
                    ),
                    version: nova_sync::Version::new(nova_config::now_ms() + 1000, 0, 999, false),
                },
            );
            store.save().unwrap();
        }
        bridge.sync_apply_and_wait(vec![DOMAIN_SETTINGS.into()]);
        assert_eq!(app.get_cache_quality(), 95.0);
        assert_eq!(read_settings().sync_overrides["quality"], 60);
        app.set_detail_poster_resolution_index(0);
        app.invoke_settings_edited("detail_poster_max_side".into());
        let raw = owner
            .lock()
            .unwrap()
            .record(DOMAIN_SETTINGS, "cache")
            .unwrap()
            .value
            .clone()
            .unwrap();
        let shared: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(shared["quality"], 60);
        assert!(shared["detail_poster_max_side"].is_null());
        bridge.set_setting_override("quality", false);
        assert_eq!(app.get_cache_quality(), 60.0);
        assert!(!read_settings().sync_overrides.contains_key("quality"));
        // Home's migration decision belongs to its layout. A local override
        // may retain the older default, but restoring the account layout must
        // not resurrect a recommendation catalog removed on another device.
        bridge.set_setting_override("home_rows", true);
        {
            let mut store = owner.lock().unwrap();
            store.apply(
                DOMAIN_SETTINGS,
                "home_layout",
                nova_sync::Record {
                    value: Some(r#"{"home_rows":[],"home_recommendations_migrated":true}"#.into()),
                    version: nova_sync::Version::new(nova_config::now_ms(), 0, 999, false),
                },
            );
            store.save().unwrap();
        }
        bridge.sync_apply_and_wait(vec![DOMAIN_SETTINGS.into()]);
        assert!(read_settings().home_row_enabled(&HomeRowSource::BecauseYouWatched));
        bridge.set_setting_override("home_rows", false);
        assert!(read_settings().home_recommendations_migrated);
        assert!(read_settings().effective_home_rows().is_empty());
        let initial = read_settings();
        app.set_show_home(false);
        app.set_show_settings(true);
        // Exercise a real page control, not just the exported callback: the
        // page must report the edit synchronously, before any debounce fires.
        app.global::<crate::Anim>().set_enabled(false);
        let tap = |element: i_slint_backend_testing::ElementHandle| {
            let p = element.absolute_position();
            let size = element.size();
            let position =
                slint::LogicalPosition::new(p.x + size.width / 2.0, p.y + size.height / 2.0);
            for event in [
                slint::platform::WindowEvent::PointerPressed {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                },
                slint::platform::WindowEvent::PointerReleased {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                },
            ] {
                app.window().dispatch_event(event);
            }
        };
        tap(i_slint_backend_testing::ElementQuery::from_root(&app)
            .match_predicate(|e| e.accessible_id().as_deref() == Some("settings:display"))
            .find_first()
            .unwrap());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        tap(
            i_slint_backend_testing::ElementHandle::find_by_element_type_name(&app, "ToggleSwitch")
                .next()
                .unwrap(),
        );
        assert_eq!(
            bridge.shared.lock().unwrap().cache_settings.date_relative,
            !initial.date_relative
        );
        app.set_discover_min_cols(6);
        app.set_torrent_dir("pending-torrent-dir".into());
        app.set_torrent_no_cache(true);
        app.set_torrent_ram_buffer_mb(128.0);
        app.invoke_save_settings();
        assert_eq!(
            bridge
                .shared
                .lock()
                .unwrap()
                .cache_settings
                .discover_min_cols,
            6,
        );
        assert_eq!(active_torrent_settings().dir, "pending-torrent-dir");
        assert_eq!(active_torrent_settings().ram_buffer_mb, 128);
        assert!(active_torrent_settings().no_cache);
        assert_eq!(read_settings().discover_min_cols, initial.discover_min_cols);

        // Destroy the page before its old 600 ms timer would have fired.
        app.set_show_settings(false);
        app.set_show_home(true);
        bridge.settings_to_ui();
        bridge.torrent_settings_to_ui();
        assert_eq!(app.get_discover_min_cols(), 6);
        assert_eq!(app.get_torrent_dir(), "pending-torrent-dir");
        assert_eq!(app.get_torrent_ram_buffer_mb(), 128.0);
        assert!(app.get_torrent_no_cache());

        // Simulate the remote projection path updating an unrelated field.
        // The timer must persist the latest backend state, not its old snapshot
        // or controls that existed before the UI refresh.
        bridge.shared.lock().unwrap().cache_settings.date_relative = false;
        bridge.settings_to_ui();
        bridge.apply_default_playback_speed(1.25);
        app.set_detail_poster_resolution_index(1);
        app.set_detail_backdrop_resolution_index(2);
        app.set_episode_thumbnail_resolution_index(3);
        app.set_player_episode_backdrop_resolution_index(9);
        app.invoke_settings_edited("player_episode_backdrop_max_side".into());
        schedule();
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(601));
        let saved = read_settings();
        assert_eq!(saved.discover_min_cols, 6);
        assert!(!saved.date_relative);
        assert_eq!(saved.playback_speed, 1.25);
        assert_eq!(saved.detail_poster_max_side, Some(240));
        assert_eq!(saved.detail_backdrop_max_side, Some(360));
        assert_eq!(saved.episode_thumbnail_max_side, Some(480));
        assert_eq!(saved.player_episode_backdrop_max_side, Some(2560));
        assert_eq!(read_torrent_settings().dir, "pending-torrent-dir");
        assert_eq!(read_torrent_settings().ram_buffer_mb, 128);
        assert!(read_torrent_settings().no_cache);
        // A queued save must not replay stale values over a newer projection.
        app.set_show_settings(true);
        app.set_show_home(false);
        app.set_discover_min_cols(5);
        app.invoke_save_settings();
        bridge
            .shared
            .lock()
            .unwrap()
            .cache_settings
            .discover_min_cols = 4;
        bridge.settings_to_ui();
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(601));
        assert_eq!(read_settings().discover_min_cols, 4);

        // Exercise the actual app persistence and reconciliation paths with a
        // stale mirror while headless changes are waiting for their callback.
        write_continue_hidden(&HashMap::from([("old".into(), 1)]));
        {
            let mut store = owner.lock().unwrap();
            let version = nova_sync::Version::new(nova_config::now_ms() + 1000, 0, 999, true);
            assert!(store.apply(
                DOMAIN_CONTINUE_HIDDEN,
                "old",
                nova_sync::Record {
                    value: None,
                    version
                }
            ));
            assert!(store.apply(
                DOMAIN_CONTINUE_HIDDEN,
                "remote",
                nova_sync::Record {
                    value: Some("3".into()),
                    version: nova_sync::Version {
                        deleted: false,
                        ..version
                    }
                }
            ));
            store.save().unwrap();
        }
        write_continue_hidden(&HashMap::from([("old".into(), 1), ("local".into(), 2)]));
        assert!(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_CONTINUE_HIDDEN, "old")
                .unwrap()
                .is_deleted(),
            "unchanged stale mirror must not resurrect a remote tombstone"
        );
        // Hide pruning is meaningful only for items with recorded activity.
        for id in ["remote", "local"] {
            bridge.shared.lock().unwrap().progress.insert(
                id.into(),
                EpisodeProgress {
                    series_id: id.into(),
                    updated_at_secs: 1,
                    ..EpisodeProgress::default()
                },
            );
        }
        bridge.sync_apply_and_wait(vec![DOMAIN_CONTINUE_HIDDEN.into()]);
        let hidden = read_continue_hidden();
        assert!(!hidden.contains_key("old"));
        assert_eq!(hidden.get("remote"), Some(&3));
        assert_eq!(hidden.get("local"), Some(&2));
        bridge.assert_desired_addon_regression();

        app.set_screenshot_format_index(6);
        app.set_screenshot_jpeg_quality(67.0);
        app.set_screenshot_webp_quality(92.0);
        app.set_screenshot_avif_quality(74.0);
        app.set_screenshot_jxl_quality(76.0);
        app.set_screenshot_show_folder(true);
        app.invoke_settings_edited("screenshot_format".into());
        bridge.persist_settings();
        let saved = read_settings();
        assert_eq!(
            saved.screenshot_format,
            nova_config::ScreenshotFormat::JxlLossy
        );
        assert_eq!(saved.screenshot_jpeg_quality, 67);
        assert_eq!(saved.screenshot_webp_quality, 92);
        assert_eq!(saved.screenshot_avif_quality, 74);
        assert_eq!(saved.screenshot_jxl_quality, 76);
        assert!(!saved.jxl_lossless_jpeg);
        assert!(saved.screenshot_show_folder);
        for (field, value) in [
            ("screenshot_format", "\"jxl_lossy\""),
            ("screenshot_jpeg_quality", "67"),
            ("screenshot_webp_quality", "92"),
            ("screenshot_avif_quality", "74"),
            ("screenshot_jxl_quality", "76"),
            ("screenshot_show_folder", "true"),
        ] {
            assert_eq!(
                owner
                    .lock()
                    .unwrap()
                    .record(DOMAIN_SETTINGS, field)
                    .unwrap()
                    .value
                    .as_deref(),
                Some(value)
            );
        }
        app.set_screenshot_format_index(0);
        app.set_screenshot_jpeg_quality(10.0);
        app.set_screenshot_webp_quality(20.0);
        app.set_screenshot_avif_quality(30.0);
        app.set_screenshot_jxl_quality(40.0);
        app.set_screenshot_show_folder(false);
        bridge.settings_to_ui();
        assert_eq!(app.get_screenshot_format_index(), 6);
        assert_eq!(app.get_screenshot_jpeg_quality(), 67.0);
        assert_eq!(app.get_screenshot_webp_quality(), 92.0);
        assert_eq!(app.get_screenshot_avif_quality(), 74.0);
        assert_eq!(app.get_screenshot_jxl_quality(), 76.0);
        assert!(app.get_screenshot_show_folder());

        // Unsupported enum values affect only their field, and remain raw on
        // disk when an unrelated supported setting is changed.
        let mut raw = serde_json::to_value(read_settings()).unwrap();
        raw["language"] = "future-language".into();
        raw["screenshot_format"] = "future-image-codec".into();
        raw["screenshot_avif_quality"] = 101.into();
        raw["screenshot_jxl_quality"] = 101.into();
        raw["date_relative"] = false.into();
        storage::try_set_str("settings", &raw.to_string()).unwrap();
        let mut recovered = read_settings();
        assert!(!recovered.date_relative);
        recovered.date_relative = true;
        write_settings(&recovered);
        let saved: serde_json::Value =
            serde_json::from_str(&storage::try_get_str("settings").unwrap().unwrap()).unwrap();
        assert_eq!(saved["language"], "future-language");
        assert_eq!(saved["screenshot_format"], "future-image-codec");
        assert_eq!(saved["screenshot_avif_quality"], 101);
        assert_eq!(saved["screenshot_jxl_quality"], 101);
        assert_eq!(saved["date_relative"], true);
        {
            let mut store = owner.lock().unwrap();
            store.set(
                DOMAIN_SETTINGS,
                "cache",
                Some(r#"{"format":"future-format","cache_images":true}"#.into()),
                0,
                999,
            );
            store.save().unwrap();
        }
        bridge.sync_apply_and_wait(vec![DOMAIN_SETTINGS.into()]);
        app.set_cache_quality(88.0);
        app.invoke_settings_edited("quality".into());
        bridge.persist_settings();
        let cache: serde_json::Value = serde_json::from_str(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "cache")
                .unwrap()
                .value
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            cache["format"], "future-format",
            "editing a different field in the group must retain unsupported enum intent"
        );
        assert_eq!(cache["quality"], 88);
        app.invoke_settings_edited("format".into());
        let cache: serde_json::Value = serde_json::from_str(
            owner
                .lock()
                .unwrap()
                .record(DOMAIN_SETTINGS, "cache")
                .unwrap()
                .value
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_ne!(
            cache["format"], "future-format",
            "only an explicit format choice replaces the unsupported value"
        );
        drop(bridge);
        drop(app);
    }
}

/// Sequenced actual UI edits; a durable receipt cannot clear newer or other-allocation edits.
pub(super) mod field_edits {
    use serde_json::{Map, Value};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_SETTINGS_TRACKER: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone)]
    enum SettingOperation {
        Set(Option<Value>),
        Category { name: String, present: bool },
        CategoryOrder(Vec<String>),
    }
    #[derive(Clone)]
    struct SettingChange {
        sequence: u64,
        operation: SettingOperation,
    }
    #[derive(Clone)]
    pub struct SettingsPatch {
        allocation: u64,
        changes: BTreeMap<Vec<String>, SettingChange>,
    }
    pub struct SettingsEdits {
        allocation: u64,
        next: u64,
        seen: Value,
        pending: BTreeMap<Vec<String>, SettingChange>,
    }
    impl SettingsEdits {
        pub fn new(applied: Value) -> Self {
            Self {
                allocation: NEXT_SETTINGS_TRACKER.fetch_add(1, Ordering::Relaxed),
                next: 0,
                seen: applied,
                pending: BTreeMap::new(),
            }
        }
        pub fn choose(&mut self, field: &str) {
            let Some(value) = self.seen.get(field).cloned() else {
                return;
            };
            self.next += 1;
            let path = vec![field.to_owned()];
            self.pending
                .retain(|key, _| key.len() <= 1 || !key.starts_with(&path));
            self.pending.insert(
                path,
                SettingChange {
                    sequence: self.next,
                    operation: SettingOperation::Set(Some(value)),
                },
            );
        }
        pub fn capture(&mut self, current: Value) -> SettingsPatch {
            let mut changes = Vec::new();
            setting_changes(&[], Some(&self.seen), Some(&current), &mut changes);
            for (path, operation) in changes {
                self.next += 1;
                if matches!(operation, SettingOperation::Set(_)) {
                    self.pending
                        .retain(|key, _| key.len() <= path.len() || !key.starts_with(&path));
                }
                self.pending.insert(
                    path,
                    SettingChange {
                        sequence: self.next,
                        operation,
                    },
                );
            }
            self.seen = current;
            self.pending()
        }
        pub fn pending(&self) -> SettingsPatch {
            SettingsPatch {
                allocation: self.allocation,
                changes: self.pending.clone(),
            }
        }
        pub fn install_applied(&mut self, applied: Value) {
            self.seen = applied;
        }
        pub fn acknowledge(&mut self, receipt: &SettingsPatch) -> bool {
            if receipt.allocation != self.allocation {
                return false;
            }
            for (path, saved) in &receipt.changes {
                if self
                    .pending
                    .get(path)
                    .is_some_and(|current| current.sequence == saved.sequence)
                {
                    self.pending.remove(path);
                }
            }
            true
        }
        pub fn revision(&self) -> u64 {
            self.next
        }
    }
    impl SettingsPatch {
        pub fn touched_fields(&self) -> impl Iterator<Item = &str> {
            self.changes
                .keys()
                .filter_map(|path| path.first().map(String::as_str))
        }
        pub fn touches(&self, field: &str) -> bool {
            self.changes
                .keys()
                .any(|path| path.first().is_some_and(|key| key == field))
        }
        pub fn is_empty(&self) -> bool {
            self.changes.is_empty()
        }
        pub fn apply(&self, committed: &mut Value) {
            let mut changes: Vec<_> = self.changes.iter().collect();
            changes.sort_by_key(|(_, change)| change.sequence);
            for (path, change) in changes {
                match &change.operation {
                    SettingOperation::Set(value) => set_setting(committed, path, value.as_ref()),
                    SettingOperation::Category { name, present } => {
                        let categories = categories_mut(committed);
                        categories.retain(|value| value.as_str() != Some(name));
                        if *present {
                            categories.push(Value::String(name.clone()));
                        }
                    }
                    SettingOperation::CategoryOrder(order) => {
                        let categories = categories_mut(committed);
                        categories.sort_by_key(|value| {
                            value
                                .as_str()
                                .and_then(|name| order.iter().position(|key| key == name))
                                .unwrap_or(usize::MAX)
                        });
                    }
                }
            }
        }
    }
    fn setting_changes(
        path: &[String],
        before: Option<&Value>,
        after: Option<&Value>,
        changes: &mut Vec<(Vec<String>, SettingOperation)>,
    ) {
        if before == after {
            return;
        }
        if path == ["categories"]
            && let (Some(Value::Array(before)), Some(Value::Array(after))) = (before, after)
        {
            let before_set: BTreeSet<_> = before.iter().filter_map(Value::as_str).collect();
            let after_set: BTreeSet<_> = after.iter().filter_map(Value::as_str).collect();
            for name in before_set.difference(&after_set) {
                changes.push((
                    vec!["categories".into(), (*name).into()],
                    SettingOperation::Category {
                        name: (*name).into(),
                        present: false,
                    },
                ));
            }
            for name in after_set.difference(&before_set) {
                changes.push((
                    vec!["categories".into(), (*name).into()],
                    SettingOperation::Category {
                        name: (*name).into(),
                        present: true,
                    },
                ));
            }
            changes.push((
                path.to_vec(),
                SettingOperation::CategoryOrder(
                    after
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                ),
            ));
            return;
        }
        if let (Some(Value::Object(before)), Some(Value::Object(after))) = (before, after) {
            let keys: BTreeSet<_> = before.keys().chain(after.keys()).collect();
            for key in keys {
                let mut next = path.to_vec();
                next.push(key.clone());
                setting_changes(&next, before.get(key), after.get(key), changes);
            }
        } else {
            changes.push((path.to_vec(), SettingOperation::Set(after.cloned())));
        }
    }
    fn set_setting(root: &mut Value, path: &[String], value: Option<&Value>) {
        let Some((key, rest)) = path.split_first() else {
            if let Some(value) = value {
                *root = value.clone();
            }
            return;
        };
        if !root.is_object() {
            *root = Value::Object(Map::new());
        }
        let object = root.as_object_mut().unwrap();
        if rest.is_empty() {
            if let Some(value) = value {
                object.insert(key.clone(), value.clone());
            } else {
                object.remove(key);
            }
        } else if value.is_some() || object.contains_key(key) {
            set_setting(
                object
                    .entry(key.clone())
                    .or_insert_with(|| Value::Object(Map::new())),
                rest,
                value,
            );
        }
    }
    fn categories_mut(root: &mut Value) -> &mut Vec<Value> {
        if !root.is_object() {
            *root = Value::Object(Map::new());
        }
        let categories = root
            .as_object_mut()
            .unwrap()
            .entry("categories")
            .or_insert_with(|| Value::Array(Vec::new()));
        if !categories.is_array() {
            *categories = Value::Array(Vec::new());
        }
        categories.as_array_mut().unwrap()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;
        #[test]
        fn explicit_choice_of_effective_default_is_a_sequenced_edit() {
            let mut tracker = SettingsEdits::new(json!({"language":"en"}));
            tracker.choose("language");
            let receipt = tracker.pending();
            assert!(!receipt.is_empty());
            assert!(receipt.touches("language"));
            let mut raw = json!({"language":"future-language", "unseen":true});
            receipt.apply(&mut raw);
            assert_eq!(raw, json!({"language":"en", "unseen":true}));
            tracker.choose("language");
            tracker.acknowledge(&receipt);
            assert!(!tracker.pending().is_empty());
        }
        #[test]
        fn unchanged_stale_ui_has_no_write_after_remote_commit() {
            let old = json!({"language":"English","date_relative":true});
            let mut tracker = SettingsEdits::new(old.clone());
            let patch = tracker.capture(old);
            assert!(patch.is_empty());
            let remote = json!({"language":"Croatian","date_relative":false,"future":13});
            let mut committed = remote.clone();
            patch.apply(&mut committed);
            assert_eq!(committed, remote);
        }
        #[test]
        fn actual_field_edits_rebase_without_reverting_unseen_remote_fields() {
            let mut tracker = SettingsEdits::new(
                json!({"language":"English","date_relative":true,"sync_overrides":{"old":true}}),
            );
            let patch = tracker.capture(json!({"language":"English","date_relative":false,"sync_overrides":{"old":true,"local":true}}));
            let mut committed = json!({"language":"Croatian","date_relative":true,"sync_overrides":{"old":true,"remote":true},"future":13});
            patch.apply(&mut committed);
            assert_eq!(
                committed,
                json!({"language":"Croatian","date_relative":false,"sync_overrides":{"old":true,"remote":true,"local":true},"future":13})
            );
        }
        #[test]
        fn old_receipt_cannot_clear_newer_or_aba_edits() {
            let mut tracker = SettingsEdits::new(json!({"enabled":false}));
            let first = tracker.capture(json!({"enabled":true}));
            tracker.capture(json!({"enabled":false}));
            tracker.capture(json!({"enabled":true}));
            assert!(tracker.acknowledge(&first));
            assert!(!tracker.pending().is_empty());
            let final_receipt = tracker.pending();
            tracker.acknowledge(&final_receipt);
            assert!(tracker.pending().is_empty());
        }
        #[test]
        fn receipt_from_an_old_same_id_allocation_is_rejected() {
            let mut old = SettingsEdits::new(json!({"enabled":false}));
            let receipt = old.capture(json!({"enabled":true}));
            let mut new = SettingsEdits::new(json!({"enabled":false}));
            new.capture(json!({"enabled":true}));
            assert!(!new.acknowledge(&receipt));
            assert!(!new.pending().is_empty());
        }
        #[test]
        fn category_edits_keep_remote_members_and_rebase_local_order() {
            let mut tracker = SettingsEdits::new(json!({"categories":["old","remove"]}));
            let patch = tracker.capture(json!({"categories":["new","old"]}));
            let mut committed = json!({"categories":["remote","old","remove"]});
            patch.apply(&mut committed);
            assert_eq!(committed, json!({"categories":["new","old","remote"]}));
            tracker.capture(json!({"categories":["old"]}));
            let aba = tracker.capture(json!({"categories":["new","old"]}));
            let mut committed = json!({"categories":["remote","old"]});
            aba.apply(&mut committed);
            assert_eq!(committed, json!({"categories":["new","old","remote"]}));
        }
        #[test]
        fn remote_ui_install_does_not_erase_unacknowledged_local_sequences() {
            let mut tracker = SettingsEdits::new(json!({"local":false,"remote":false}));
            let local = tracker.capture(json!({"local":true,"remote":false}));
            tracker.install_applied(json!({"local":true,"remote":true}));
            assert!(!tracker.pending().is_empty());
            tracker.acknowledge(&local);
            assert!(
                tracker
                    .capture(json!({"local":true,"remote":true}))
                    .is_empty()
            );
        }
    }
}
