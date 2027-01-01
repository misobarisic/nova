//! What Nova tells Kit's `nova-diagnostics` about itself, and where its answers
//! go in the window. Tracing, the saved log, the startup timeline, the
//! last-exit record and the connectivity probe themselves live in Kit.
use crate::AppWindow;
use nova_diagnostics::last_exit::{Entry, Text};
use nova_diagnostics::{Product, connectivity, last_exit};
use nova_ui::backend_text as text;

/// File names, tags and the data folder are what existing installs already
/// have on disk and in `adb logcat` instructions: do not change them.
pub(crate) const PRODUCT: Product = Product {
    name: "Nova",
    version: crate::version::DISPLAY,
    log_name: "nova",
    thread_prefix: "nova",
    logcat_tag: c"Nova",
    startup_tag: c"NovaStartup",
    startup_env: "NOVA_STARTUP_TRACE",
    data_dir: nova_config::app_data_dir,
};

pub(crate) fn init() {
    nova_diagnostics::init(&PRODUCT);
}

/// Fill About's "why it last closed", or clear it once that is no longer
/// recent. Android only keeps the reasons; elsewhere there is never an entry.
pub(crate) fn publish_last_exit(app: &AppWindow) {
    let (title, detail) = last_exit::entry(exit_text)
        .map_or_else(Default::default, |Entry { title, detail }| (title, detail));
    app.set_last_exit_title(title.into());
    app.set_last_exit_detail(detail.into());
}

fn exit_text(sentence: Text) -> String {
    match sentence {
        Text::Crashed => text::tr("Nova crashed").into(),
        Text::NotResponding => text::tr("Nova stopped responding").into(),
        Text::LowMemory => text::tr("The device ran low on memory").into(),
        Text::Killed => text::tr("Android closed Nova").into(),
        Text::Unknown => text::tr("Nova closed unexpectedly").into(),
        Text::Ago(seconds) => text::ago(seconds),
    }
}

/// Show the offline pill (`AppWindow.offline`) while there is no network route.
pub(crate) fn watch_connectivity(app: slint::Weak<AppWindow>) {
    connectivity::start(move |offline| {
        let app = app.clone();
        slint::invoke_from_event_loop(move || {
            if let Some(app) = app.upgrade() {
                app.set_offline(offline);
            }
        })
        .is_ok()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Existing installs keep their log, and the documented `adb logcat` and
    /// environment names keep working.
    #[test]
    fn product_names_match_existing_installs() {
        assert_eq!(PRODUCT.name, "Nova");
        assert_eq!(PRODUCT.version, crate::version::DISPLAY);
        assert_eq!(PRODUCT.log_name, "nova");
        assert_eq!(PRODUCT.thread_prefix, "nova");
        assert_eq!(PRODUCT.logcat_tag, c"Nova");
        assert_eq!(PRODUCT.startup_tag, c"NovaStartup");
        assert_eq!(PRODUCT.startup_env, "NOVA_STARTUP_TRACE");
        assert_eq!((PRODUCT.data_dir)(), nova_config::app_data_dir());
    }
}
