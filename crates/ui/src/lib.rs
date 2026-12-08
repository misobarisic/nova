// The generated Slint components: the catalog AppWindow, whose last child is
// the player overlay used by both the mpv and the HTML5-video players.
//
// Kept in its own leaf crate so edits to the app logic (crate `nova`'s
// `src/app.rs`) no longer re-expand and re-typecheck this large generated
// code on every debug rebuild — it only rebuilds when a `.slint` file changes.
pub mod backend_text;
mod fonts;
pub use fonts::initialize_fonts;

mod generated {
    slint::include_modules!();
}
// Model types and globals preserve their existing public paths. AppWindow's
// wrapper installs the factory for production and headless callers alike.
pub use generated::*;
// Imported library models are not re-exported by Slint 1.18's generator.
// Preserve Nova's public model paths while sharing the leaf's exact types.
pub use nova_ui_shared::{
    AddonBrowserRow, AddonRow, BookmarkSceneRow, BookmarkTitleRow, CalCell, CalendarDay,
    CalendarRelease, CastDeviceRow, CastTextTrackRow, CatalogGroupMemberRow, CatalogGroupingRow,
    CategoryRow, ChapterRow, CompletionDestination, ContinueRow, DetailActionRow, DetailInfo,
    DownloadEpisode, DownloadGroup, DownloadRow, EpisodeRow, HomeCatalogCard, HomeCatalogRow,
    HomeCatalogSection, JournalMonthRow, JournalSessionRow, JournalTitleRow, LicenseSource,
    MediaCard, PartyMemberRow, PlayerStatsRow, PluginSettingRow, ProfileRow, RemoteBookmarkRow,
    RemoteChapterRow, RemoteDeviceRow, RemoteOfferRow, SceneBookmarkRow, SeasonCard,
    SettingSyncInfo, SheetItem, SmartCollectionRow, SmartOfflineRow, StreamRow, SyncInspectorRow,
    SyncInvite, SyncPeer, ThemePalette, TrackRow, TrackingAccountRow, TrackingCandidateRow,
    TrackingLinkRow, TrackingMappingRow, TrackingSetupRow, UpcomingRow, WatchQueueRow,
};
// Native page callbacks route through AppWindow without keeping it alive.
macro_rules! forward_app_callbacks {
    ($app:expr, $bridge:expr; recover_focus; $($callbacks:tt)*) => {
        crate::forward_app_callbacks!(@forward $app, $bridge, true; $($callbacks)*);
    };
    ($app:expr, $bridge:expr; $($callbacks:tt)*) => {
        crate::forward_app_callbacks!(@forward $app, $bridge, false; $($callbacks)*);
    };
    (@forward $app:expr, $bridge:expr, $recover:expr; $($callback:ident => $invoke:ident($($arg:ident),*)),* $(,)?) => {{
        let bridge = $bridge;
        $(let weak = $app.as_weak();
        bridge.$callback(move |$($arg),*| {
            weak.upgrade().map(|app| {
                let result = app.$invoke($($arg),*);
                // The callback may have removed its own focused delegate.
                if $recover {
                    crate::page_factories::recover_after_callback(&app);
                }
                result
            }).unwrap_or_default()
        });)*
    }};
}
pub(crate) use forward_app_callbacks;

mod catalog_grouping_bridge;
mod cinema;
mod collection_factories;
mod completion_bridge;
mod page_factories;
mod party_bridge;
mod playback_factories;
mod remote_bridge;
mod settings_factory;
mod window;
pub use window::AppWindow;

/// Local AND search over Unicode lowercase, whitespace-separated terms.
/// The caller supplies localized labels and the registry's English aliases.
pub fn settings_search_matches(query: &str, haystack: &str) -> bool {
    let haystack = haystack.to_lowercase();
    query
        .split_whitespace()
        .all(|term| haystack.contains(&term.to_lowercase()))
}

/// Apply a device's display preference without remounting any controls.
/// Always derive from the standard palette so toggling off restores every token.
/// Nova's Cinema surfaces replace the kit's (shared with nova-reader) navy ones.
pub fn apply_theme(app: &AppWindow, true_black: bool) {
    use slint::ComponentHandle;
    let theme = app.global::<Theme>();
    let mut palette = theme.get_standard();
    cinema::apply_cinema(&mut palette);
    let accent = nova_config::AccentColor::from_index(app.get_accent_color());
    apply_accent(&mut palette, accent);
    if !true_black && app.get_background_style_index() == 1 {
        // The tinted ramp keys off the kit's accent hue: the kit bakes one
        // artwork fade per preset for it, and Cinema's warmer amber mark
        // would leave a seam where the fade meets the canvas.
        let tint = match accent {
            nova_config::AccentColor::Amber => slint::Color::from_rgb_u8(0xfb, 0xbf, 0x24),
            _ => palette.accent,
        };
        apply_background_tint(&mut palette, tint);
    }
    if true_black {
        let black = slint::Color::from_rgb_u8(0, 0, 0);
        palette.canvas = black;
        palette.artwork_canvas = black;
        palette.artwork_backdrop = black;
        palette.nav_bottom = black;
        palette.nav_rail = black;
        palette.scrim_artwork = black;
        palette.episode_card = black;
        palette.scrim_episode_card = black;
        palette.season_scrim = theme.get_black_season_scrim();
        // True black also flattens neutral cards and controls. Keep accents,
        // status badges and artwork intact, and use outlines for separation.
        palette.card = black.into();
        palette.popup = black;
        palette.category_panel = black;
        palette.control = black;
        palette.hero_control = black;
        palette.hero_metadata_badge = black;
        palette.settings_control = black;
        palette.stream_card = black;
        palette.season_card = black;
        palette.episode_placeholder = black;
        palette.episode_toolbar = black;
        palette.episode_search = black;
        palette.episode_empty_panel = black;
        palette.home_artwork_placeholder = black;
        palette.calendar_control = black;
        palette.tracking_control = black;
        palette.tracking_mapping = black;
        palette.tracking_panel = black;
        palette.tracking_service_control = black;
        palette.player_menu = black;
        let hover = slint::Color::from_rgb_u8(18, 18, 18);
        palette.control_hover = hover;
        palette.hero_control_hover = hover;
        palette.detail_filter_hover = hover;
        palette.input_hover = hover;
        palette.settings_control_hover = hover;
        palette.tracking_control_hover = hover;
        palette.popup_divider = slint::Color::from_rgb_u8(32, 32, 32);
        let outline = slint::Color::from_rgb_u8(48, 48, 48);
        palette.control_border = outline;
        palette.step_border = outline;
        palette.border_soft = slint::Color::from_argb_u8(48, 255, 255, 255);
        palette.border_card = slint::Color::from_argb_u8(32, 255, 255, 255);
        palette.border_subtle = slint::Color::from_argb_u8(24, 255, 255, 255);
    }
    // Button style Pill is a radius every control caps at half its height.
    theme.set_button_corner_radius(app.get_button_corner_radius().round().clamp(0.0, 100.0));
    theme.set_card_corner_radius(app.get_card_corner_radius().round().clamp(0.0, 24.0));
    theme.set_card_spacing(app.get_card_spacing().round().clamp(0.0, 32.0));
    theme.set_status_bar_gradient(app.get_status_bar_gradient().round().clamp(0.0, 100.0));
    theme.set_transparent_navbar(app.get_transparent_navbar());
    theme.set_home_backdrop_size(app.get_home_backdrop_size().clamp(0, 2));
    theme.set_detail_backdrop_size(app.get_detail_backdrop_size().clamp(0, 2));
    theme.set_hero_title_alignment(app.get_hero_title_alignment().clamp(0, 2));
    theme.set_true_black(true_black);
    theme.set_accent_tinted(!true_black && app.get_background_style_index() == 1);
    theme.set_accent_color_index(
        nova_config::AccentColor::from_index(app.get_accent_color()).index(),
    );
    theme.set_current(palette);
}

/// Derive a restrained surface ramp from the accent's hue. Equal peak channel
/// values keep the presets similarly dark; lightness steps keep cards and menus
/// distinct. Video scrims, semantic badges, text and artwork stay neutral/intact.
fn apply_background_tint(palette: &mut ThemePalette, accent: slint::Color) {
    use i_slint_core::graphics::{GradientStop, LinearGradientBrush};
    use slint::{Brush, Color};
    let peak = u16::from(accent.red().max(accent.green()).max(accent.blue())).max(1);
    let surface = |level: u8| {
        let channel = |value: u8| level + (u16::from(value) * 12 / peak) as u8;
        Color::from_rgb_u8(
            channel(accent.red()),
            channel(accent.green()),
            channel(accent.blue()),
        )
    };
    let canvas = surface(12);
    let card = surface(22);
    let popup = surface(28);
    let control = surface(32);
    let hover = surface(42);
    palette.canvas = canvas;
    palette.artwork_canvas = canvas;
    palette.artwork_backdrop = canvas;
    palette.nav_bottom = canvas;
    palette.nav_rail = canvas;
    palette.scrim_artwork = canvas;
    palette.card = card.into();
    palette.popup = popup;
    palette.popup_divider = surface(45);
    palette.category_panel = popup;
    palette.control = control;
    palette.settings_control = control;
    palette.hero_control = control;
    palette.hero_metadata_badge = card;
    palette.stream_card = card;
    palette.season_card = card;
    palette.episode_card = card;
    palette.scrim_episode_card = card;
    palette.episode_placeholder = card;
    palette.episode_toolbar = card;
    palette.episode_search = popup;
    palette.episode_empty_panel = card;
    palette.home_artwork_placeholder = card;
    palette.calendar_control = control;
    palette.tracking_control = control;
    palette.tracking_mapping = card;
    palette.tracking_panel = popup;
    palette.tracking_service_control = control;
    palette.player_menu = popup;
    palette.control_hover = hover;
    palette.input_hover = hover;
    palette.settings_control_hover = hover;
    palette.hero_control_hover = hover;
    palette.detail_filter_hover = hover;
    palette.episode_search_hover = hover;
    palette.tracking_control_hover = hover;
    palette.control_border = surface(55);
    palette.step_border = surface(55);
    palette.slider_track = surface(42);
    palette.season_scrim = Brush::LinearGradient(LinearGradientBrush::new(
        180.0,
        [
            GradientStop {
                position: 0.0,
                color: Color::from_argb_u8(0, canvas.red(), canvas.green(), canvas.blue()),
            },
            GradientStop {
                position: 1.0,
                color: Color::from_argb_u8(192, canvas.red(), canvas.green(), canvas.blue()),
            },
        ],
    ));
}

/// Accent roles are deliberately separate from status badges, service branding
/// and neutral surfaces. Filled actions are a solid `fill` with `ink` (dark ink
/// on every bright accent, white on violet); focus stays the neutral white ring.
fn apply_accent(palette: &mut ThemePalette, accent: nova_config::AccentColor) {
    use nova_config::AccentColor;
    use slint::{Brush, Color};
    // (mark, fill, soft/text, hover fill, pressed fill, dark, ink)
    let (base, fill, soft, hover, pressed, dark, ink) = match accent {
        AccentColor::Purple => (
            0x8b5cf6, 0x7c4df0, 0xb9a3ff, 0x8255f0, 0x6d3fe0, 0x3a2a6e, 0xffffff,
        ),
        AccentColor::Orange => (
            0xff8b35, 0xff8b35, 0xffbd88, 0xffa157, 0xed7620, 0x783b15, 0x1a0c04,
        ),
        AccentColor::Blue => (
            0x67a9ff, 0x67a9ff, 0xa4ccff, 0x82baff, 0x4890ea, 0x244975, 0x0b1420,
        ),
        AccentColor::Teal => (
            0x36d0b4, 0x36d0b4, 0x86e5d4, 0x5cddc5, 0x18b79d, 0x18594e, 0x06201b,
        ),
        AccentColor::Rose => (
            0xfb7185, 0xfb7185, 0xfdb1bc, 0xff8d9e, 0xed5d74, 0x762636, 0x1f0a0e,
        ),
        AccentColor::Cyan => (
            0x22d3ee, 0x22d3ee, 0x91eaf6, 0x5cdeef, 0x0db7d0, 0x115666, 0x04191d,
        ),
        AccentColor::Amber => (
            0xf5b544, 0xe9a914, 0xffc766, 0xf2b52e, 0xd99a0b, 0x5c430c, 0x1a1206,
        ),
        AccentColor::Lime => (
            0xa3e635, 0xa3e635, 0xcff18a, 0xb9ed5c, 0x8ccd21, 0x425c13, 0x142004,
        ),
    };
    let rgb = |value: u32| Color::from_rgb_u8((value >> 16) as u8, (value >> 8) as u8, value as u8);
    let alpha = |value, opacity| {
        let c = rgb(value);
        Color::from_argb_u8(opacity, c.red(), c.green(), c.blue())
    };
    palette.accent = rgb(base);
    palette.accent_soft = rgb(soft);
    palette.accent_vivid = rgb(soft);
    palette.accent_hover = rgb(hover);
    palette.accent_pressed = rgb(pressed);
    palette.on_accent = rgb(ink);
    palette.toggle_knob_active = rgb(ink);
    palette.focus_soft = alpha(base, 96);
    palette.text_selected = rgb(soft);
    palette.selection_fill = rgb(dark);
    palette.selection_wash = alpha(base, 43);
    palette.input_selection = alpha(base, 85);
    palette.search_icon_focused = rgb(soft);
    palette.search_active_wash = alpha(base, 36);
    palette.settings_selected_wash = alpha(base, 34);
    // No glow edge on filled buttons: a solid fill is the whole affordance.
    palette.primary_button_border = Color::from_argb_u8(0, 0, 0, 0);
    palette.pairing_prompt = rgb(dark);
    palette.text_download = rgb(soft);
    palette.stream_download = rgb(dark);
    palette.download_track = alpha(base, 64);
    palette.text_search_match = rgb(soft);
    palette.text_episode_counter = rgb(soft);
    // Episode/status badges retain white text on a darker accent fill.
    palette.episode_number_badge = alpha(dark, 240);
    palette.episode_number_border = rgb(base);
    palette.text_calendar_today = rgb(soft);
    palette.text_tracking_notice = rgb(soft);
    palette.nav_selected = alpha(base, 43);
    palette.player_progress_fill = rgb(base);
    palette.primary_button = Brush::SolidColor(rgb(fill));
    palette.primary_button_hover = Brush::SolidColor(rgb(hover));
    palette.progress_fill = Brush::SolidColor(rgb(base));
}

#[cfg(test)]
mod search_tests {
    #[test]
    fn matches_all_terms_in_any_order_and_language() {
        use super::settings_search_matches as matches;
        assert!(matches("  WEBP  quality ", "Kvaliteta JPEG WebP Quality"));
        assert!(matches("kvaliteta", "Kvaliteta JPEG WebP Quality"));
        assert!(matches("", "Home"));
        assert!(!matches("quality tracking", "Quality JPEG WebP"));
    }
}
