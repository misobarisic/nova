// Nova's "Cinema" surface palette: warm charcoal (hue ~30°, low chroma), so
// artwork carries the colour and the chrome reads as a dimmed theatre.
//
// nova-kit's `Theme.standard` is shared with nova-reader and stays untouched:
// Nova derives its palette from it here, on the Rust side, before applying the
// accent and the true-black / accent-tinted variants. The design reference is
// the redesign preview's `tokens.css` (direction A).
use crate::ThemePalette;
use slint::{Brush, Color};

const fn rgb(value: u32) -> Color {
    Color::from_argb_u8(255, (value >> 16) as u8, (value >> 8) as u8, value as u8)
}

const fn rgba(value: u32, alpha: u8) -> Color {
    Color::from_argb_u8(alpha, (value >> 16) as u8, (value >> 8) as u8, value as u8)
}

// Surface ramp: raised surfaces only step up in lightness, never bluer.
pub(crate) const CANVAS: u32 = 0x12100e;
const SUNK: u32 = 0x0c0b09;
const RAISED: u32 = 0x1b1815;
const OVERLAY: u32 = 0x23201c;
const CONTROL: u32 = 0x2a2622;
const HOVER: u32 = 0x36302a;
const OUTLINE: u32 = 0x3a342e;
// Text: >= 15:1, >= 9:1 and >= 4.8:1 on every surface up to CONTROL.
const TEXT: u32 = 0xf4efe8;
const TEXT_2: u32 = 0xc9c0b5;
const TEXT_META: u32 = 0xb8afa4;
const TEXT_3: u32 = 0xa39a90;
const TEXT_DISABLED: u32 = 0x6a625a;

/// Replace every neutral (navy) role of the shared standard palette with the
/// warm Cinema ramp. Accent roles are set afterwards by `apply_accent`.
pub(crate) fn apply_cinema(p: &mut ThemePalette) {
    p.canvas = rgb(CANVAS);
    p.artwork_canvas = rgb(CANVAS);
    p.card = Brush::SolidColor(rgb(RAISED));
    p.popup = rgb(OVERLAY);
    p.popup_divider = rgb(0x2f2a25);
    p.category_panel = rgb(RAISED);
    p.control = rgb(CONTROL);
    p.control_hover = rgb(HOVER);
    p.input_hover = rgb(0x2f2a25);
    p.control_border = rgb(OUTLINE);
    p.step_border = rgb(OUTLINE);
    p.slider_track = rgb(HOVER);
    p.input_disabled_mark = rgb(0x5a524a);
    p.text_primary = rgb(TEXT);
    p.text_secondary = rgb(TEXT_2);
    p.text_muted = rgb(TEXT_3);
    p.text_hint = rgb(TEXT_3);
    p.text_disabled = rgb(TEXT_DISABLED);
    p.icon_disabled = rgb(0x5e5750);
    p.text_settings = rgb(TEXT_2);
    p.search_icon = rgb(TEXT_3);

    p.settings_control = rgb(CONTROL);
    p.settings_control_hover = rgb(HOVER);
    p.destructive_control = rgb(0x3a1e1e);
    p.destructive_control_hover = rgb(0x4c2626);
    p.toggle_knob = rgb(0xe6ddd2);
    p.settings_icon_muted = rgb(0x8a8178);
    p.removal_prompt = rgb(0x2a1818);
    p.dialog_border = rgb(OUTLINE);

    p.detail_filter_hover = rgb(HOVER);
    p.text_filter = rgb(TEXT_2);
    p.pager_hover = rgb(HOVER);
    p.pager_roomy = rgb(OVERLAY);
    p.pager_disabled_border = rgb(CONTROL);
    p.text_detail_metadata = rgb(TEXT_META);
    p.hero_control_hover = rgba(OUTLINE, 0xe0);
    p.hero_control = rgba(CANVAS, 0xb8);
    p.stream_card = rgb(RAISED);
    p.text_hero_icon = rgb(TEXT);
    p.text_hero_metadata = rgb(0xd6cdc2);
    p.hero_metadata_badge = rgba(OVERLAY, 0xb0);
    p.text_hero_badge = rgb(0xd6cdc2);
    p.text_description = rgb(TEXT_2);
    p.hero_library_hover = rgb(OUTLINE);
    p.hero_library = rgba(CONTROL, 0xcc);
    p.text_detail_tab = rgb(TEXT_META);
    p.season_card = rgb(RAISED);
    p.season_caption = rgba(RAISED, 0xb8);
    p.text_episode_metadata = rgb(TEXT_META);
    p.episode_placeholder = rgb(OVERLAY);
    p.episode_toolbar = rgb(RAISED);
    p.episode_search_hover = rgb(HOVER);
    p.episode_search = rgb(CONTROL);
    p.icon_episode_search = rgb(TEXT_2);
    p.episode_empty_panel = rgb(SUNK);
    p.episode_card = rgb(0x16130f);
    p.text_episode_hint = rgb(TEXT_3);
    p.text_context_menu = rgb(TEXT_2);

    p.home_badge = rgba(SUNK, 0xdd);
    p.home_artwork_placeholder = rgb(OVERLAY);
    p.home_progress_track = rgba(0xffffff, 0x2e);
    p.text_home_badge = rgb(0xd6cdc2);
    p.text_home_title = rgb(TEXT);
    p.text_home_date = rgb(TEXT_3);
    p.text_home_metadata = rgb(TEXT_META);
    p.text_calendar_day = rgb(TEXT);
    p.calendar_border = rgb(CONTROL);
    p.calendar_control = rgb(RAISED);
    p.text_home_type = rgb(0xe6ddd2);
    p.home_divider = rgb(CONTROL);

    p.tracking_control_hover = rgb(HOVER);
    p.tracking_control = rgb(CONTROL);
    p.text_tracking_primary = rgb(TEXT);
    p.tracking_toggle = rgb(CONTROL);
    p.tracking_mapping = rgb(RAISED);
    p.tracking_panel = rgb(RAISED);
    p.tracking_handle = rgb(0x4a433c);
    p.tracking_service_control = rgb(OVERLAY);

    // Navigation sits on the sunk surface; selection is an accent wash (set
    // with the accent), without a border or glow.
    p.nav_bottom = rgb(SUNK);
    p.nav_rail = rgb(SUNK);
    p.nav_shadow = rgba(0x000000, 0x80);
    p.nav_icon_inactive = rgb(TEXT_3);
    p.nav_label_inactive = rgb(TEXT_META);
    p.nav_selected_border = Color::from_argb_u8(0, 0, 0, 0);
    p.nav_selected_glow = Color::from_argb_u8(0, 0, 0, 0);

    p.player_menu = rgb(RAISED);
    p.player_control_hover = rgb(HOVER);
    p.player_control = rgba(CANVAS, 0xcc);
    p.player_close_hover = rgb(HOVER);
    p.player_tooltip = rgba(RAISED, 0xf0);
    p.text_resume_hint = rgb(TEXT_2);

    // Focus: a white ring readable on cards, artwork and accent fills (19:1).
    p.focus_ring = rgb(0xffffff);
    p.scrim_artwork = rgb(CANVAS);
    p.scrim_episode_card = rgb(0x16130f);
    p.season_scrim = crate::cinema::fade(CANVAS, 0xc0);
}

/// Vertical fade from transparent to `colour` at `alpha`.
pub(crate) fn fade(colour: u32, alpha: u8) -> Brush {
    use i_slint_core::graphics::{GradientStop, LinearGradientBrush};
    Brush::LinearGradient(LinearGradientBrush::new(
        180.0,
        [
            GradientStop {
                position: 0.0,
                color: rgba(colour, 0),
            },
            GradientStop {
                position: 1.0,
                color: rgba(colour, alpha),
            },
        ],
    ))
}
