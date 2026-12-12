//! Native window chrome that follows the app theme.
//!
//! Windows draws the title bar itself, so by default it stays system white
//! (or system dark) above Nova's dark canvas. On Windows 11 DWM accepts an
//! explicit caption/text/border colour; on Windows 10 (20H1+) only the
//! immersive dark-mode switch exists, which still swaps the white bar for a
//! dark one. Both are applied from the live `Theme.current` palette so accent
//! tint, True Black and the in-window player all carry into the caption.
//!
//! Polled from the UI tick (like the media-controls HWND): winit creates the
//! native window only once the event loop runs, and the theme can change at
//! any time. The DWM calls happen only when the wanted colours change.

use super::Bridge;

pub(super) struct Service {
    #[cfg(target_os = "windows")]
    applied: Option<Chrome>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Chrome {
    hwnd: isize,
    caption: u32,
    text: u32,
    dark: bool,
}

impl Service {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            applied: None,
        }
    }

    pub(super) fn publish(&mut self, bridge: &Bridge) {
        #[cfg(target_os = "windows")]
        self.publish_windows(bridge);
        #[cfg(not(target_os = "windows"))]
        let _ = bridge;
    }

    #[cfg(target_os = "windows")]
    fn publish_windows(&mut self, bridge: &Bridge) {
        use slint::ComponentHandle;
        use slint::winit_030::WinitWindowAccessor;
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Some(app) = bridge.app() else { return };
        let Some(hwnd) = app
            .window()
            .with_winit_window(|window| match window.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                _ => None,
            })
            .flatten()
        else {
            return;
        };
        let palette = app.global::<crate::Theme>().get_current();
        // The in-window player paints black edge to edge; a canvas-coloured
        // caption above it would read as a stripe.
        let caption = if app.get_player_open() {
            slint::Color::from_rgb_u8(0, 0, 0)
        } else {
            palette.artwork_canvas
        };
        let text = palette.text_bright;
        let wanted = Chrome {
            hwnd,
            caption: colorref(caption),
            text: colorref(text),
            dark: luminance(caption) < 0.5,
        };
        if self.applied == Some(wanted) {
            return;
        }
        apply(&wanted);
        self.applied = Some(wanted);
    }
}

/// `COLORREF` is `0x00BBGGRR`; DWM ignores alpha.
#[cfg(target_os = "windows")]
fn colorref(color: slint::Color) -> u32 {
    u32::from(color.red()) | (u32::from(color.green()) << 8) | (u32::from(color.blue()) << 16)
}

#[cfg(target_os = "windows")]
fn luminance(color: slint::Color) -> f32 {
    (0.2126 * f32::from(color.red())
        + 0.7152 * f32::from(color.green())
        + 0.0722 * f32::from(color.blue()))
        / 255.0
}

#[cfg(target_os = "windows")]
fn apply(chrome: &Chrome) {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
    };

    let hwnd = HWND(chrome.hwnd as *mut c_void);
    let set = |attribute: DWMWINDOWATTRIBUTE, value: u32| {
        // SAFETY: `hwnd` is this process's live top-level window (read from
        // winit on the UI thread this tick); the value outlives the call and
        // its size is passed alongside it.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&raw const value).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        }
    };
    // Windows 10 20H1+: light/dark system caption. Builds 1809-1909 only
    // know the undocumented attribute 19 for the same switch.
    if set(DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(chrome.dark)).is_err() {
        let _ = set(DWMWINDOWATTRIBUTE(19), u32::from(chrome.dark));
    }
    // Windows 11 22000+: exact colours. Older builds reject these, leaving
    // the dark-mode caption above in place.
    if set(DWMWA_CAPTION_COLOR, chrome.caption).is_ok() {
        let _ = set(DWMWA_TEXT_COLOR, chrome.text);
        let _ = set(DWMWA_BORDER_COLOR, chrome.caption);
    }
}
