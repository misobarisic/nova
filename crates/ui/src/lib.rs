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
// Imported library models are not re-exported by Slint 1.19's generator.
// Preserve Nova's public model paths while sharing the leaf's exact types.
pub use nova_ui_shared::{
    AddonBrowserRow, AddonRow, BookmarkSceneRow, BookmarkTitleRow, CalCell, CalendarDay,
    CalendarRelease, CastDeviceRow, CastTextTrackRow, CatalogGroupMemberRow, CatalogGroupingRow,
    CategoryRow, ChapterRow, CompletionDestination, ContinueRow, DetailActionRow, DetailInfo,
    DownloadEpisode, DownloadGroup, DownloadRow, EpisodeRow, FeaturedSlideData, HomeCatalogCard,
    HomeCatalogRow, HomeCatalogSection, JournalBar, JournalKinds, JournalRank, JournalSessionRow,
    LibraryFacetOption, LicenseSource, LocalChoiceRow, LocalFolderRow, LocalResultRow, MediaCard,
    PartyMemberRow, PlayerStatsRow, PluginSettingRow, ProfileRow, RemoteBookmarkRow,
    RemoteChapterRow, RemoteDeviceRow, RemoteOfferRow, ReviewFinish, ReviewMoment, ReviewMonth,
    SceneBookmarkRow, SeasonCard, SettingSyncInfo, SheetItem, SmartCollectionRow, SmartOfflineRow,
    StreamRow, SyncInspectorRow, SyncInvite, SyncPeer, ThemePalette, TrackRow, TrackingAccountRow,
    TrackingCandidateRow, TrackingLinkRow, TrackingMappingRow, TrackingSetupRow, UpcomingRow,
    WatchQueueRow,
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

// A factory for a page that takes focus itself when it mounts. The page is
// built only when its host's ComponentContainer appears, never at startup.
macro_rules! page_factory {
    ($app:expr, $module:path) => {
        crate::page_factory!($app, $module, |_app, _page| {})
    };
    // `$mounted` connects the bridge to the freshly built page.
    ($app:expr, $module:path, |$owner:ident, $page:ident| $mounted:block) => {{
        let weak = $app.as_weak();
        slint::ComponentFactory::new(move |context| {
            let app = weak.upgrade()?;
            <$module>::new_embedded_with_shared_globals(context, app.shared_globals_novauishared())
                .inspect(|page| {
                    let ($owner, $page) = (&app, page);
                    $mounted
                })
                .inspect_err(|error| {
                    eprintln!("nova-ui: could not attach {}: {error}", stringify!($module));
                })
                .ok()
        })
    }};
}
pub(crate) use page_factory;

mod activity_factories;
mod catalog_grouping_bridge;
mod collection_factories;
mod completion_bridge;
mod overlay_factories;
mod page_factories;
mod party_bridge;
mod playback_factories;
mod remote_bridge;
mod settings_factory;
mod tools_factories;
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
/// The kit's standard palette is Nova's Cinema look; the accent, accent-tinted
/// surfaces and true black are the kit's shared derivations.
pub fn apply_theme(app: &AppWindow, true_black: bool) {
    use slint::ComponentHandle;
    let theme = app.global::<Theme>();
    let mut palette = theme.get_standard();
    let accent = nova_config::AccentColor::from_index(app.get_accent_color());
    nova_ui_base::cinema_apply_accent!(palette, accent.index());
    if !true_black && app.get_background_style_index() == 1 {
        let tint =
            nova_ui_base::cinema_rgb!(nova_ui_base::cinema::accent_preset(accent.index()).tint);
        nova_ui_base::cinema_apply_background_tint!(palette, tint);
    }
    if true_black {
        nova_ui_base::cinema_apply_true_black!(palette, theme.get_black_season_scrim());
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
