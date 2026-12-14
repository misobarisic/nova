//! Update checks and the in-app updater. The whole flow (GitHub check, the
//! per-device file, verified download, Android installer / Windows swap /
//! AppImage replace, leftover cleanup) lives in nova-kit's `nova-update`; this
//! module is Nova's side of it: the [`Product`] description and the `Host`
//! that maps the flow onto the window's About, notice and dialog properties,
//! the device-local `updates:v1` key and Nova's translated texts.
use super::*;
use nova_ui::backend_text as text;
use nova_update::Product;
use nova_update::flow::{Host, Text, Updater};

#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub(crate) use nova_update::appimage::wait_for_previous_instance;

/// Device-local and never synced: whether to check and what to skip is a
/// per-device choice.
const KEY: &str = "updates:v1";

/// Nova as the updater sees it. Release files are named by
/// `.github/scripts/package-{android.py,windows.sh,linux.sh}`.
pub(crate) fn product() -> Product {
    Product {
        name: "Nova",
        repo: "misobarisic/nova",
        asset_prefix: "Nova",
        version: crate::version::BASE,
        release_build: crate::version::is_release(),
        temp_prefix: ".nova-update-",
        windows_exe: "nova.exe",
        windows_required: &["nova.exe", "libmpv-2.dll"],
        android_installer: "dev.misob.nova.NovaUpdateInstaller",
    }
}

struct NovaHost {
    app: slint::Weak<AppWindow>,
}

impl NovaHost {
    fn with(&self, f: impl FnOnce(&AppWindow)) {
        if let Some(app) = self.app.upgrade() {
            f(&app);
        }
    }
}

impl Host for NovaHost {
    fn load(&self) -> Option<String> {
        storage::get_str(KEY)
    }

    fn store(&self, json: &str) {
        storage::set_str(KEY, json);
    }

    fn foreground(&self) -> bool {
        remote_playback::is_foreground()
    }

    fn busy(&self) -> bool {
        self.app
            .upgrade()
            .is_none_or(|app| app.get_player_open() || app.get_onboarding_visible())
    }

    fn set_available(&self, available: bool, latest: &str) {
        self.with(|app| {
            app.set_update_available(available);
            app.set_update_latest_version(latest.into());
        });
    }

    fn set_status(&self, status: i32) {
        self.with(|app| app.set_update_status(status));
    }

    fn set_automatic(&self, enabled: bool) {
        self.with(|app| app.set_update_automatic(enabled));
    }

    fn set_beta(&self, enabled: bool) {
        self.with(|app| app.set_update_beta(enabled));
    }

    fn set_notice_visible(&self, visible: bool) {
        self.with(|app| app.set_update_notice_visible(visible));
    }

    fn set_dialog_visible(&self, visible: bool) {
        self.with(|app| app.set_update_dialog_visible(visible));
    }

    fn set_dialog(&self, phase: i32, message: &str) {
        self.with(|app| {
            app.set_update_dialog_phase(phase);
            app.set_update_dialog_message(message.into());
        });
    }

    fn set_dialog_notes(&self, notes: &str) {
        self.with(|app| app.set_update_dialog_notes(notes.into()));
    }

    fn set_progress(&self, fraction: f32) {
        self.with(|app| app.set_update_progress(fraction));
    }

    fn text(&self, text: Text) -> String {
        text::tr(match text {
            Text::NoFile => "This release has no file for Nova's in-app updater.",
            Text::CantUpdateHere => "Nova can't update itself here.",
            Text::CantUpdateReleaseOpened => {
                "Nova can't update itself here. The release page was opened."
            }
            Text::NotWritable => {
                "The folder can't be written to, so Nova can't update itself here."
            }
            Text::NoSpaceDisk => "Not enough free disk space for the update.",
            Text::NoSpaceStorage => "Not enough free storage for the update.",
            Text::DownloadFailed => "The update could not be downloaded.",
            Text::DownloadFailedRetry => {
                "The update could not be downloaded. Check your connection and try again."
            }
            Text::VerifyFailed => "The download did not match the release. Try again.",
            Text::AllowInstall => "Allow Nova to install apps in Android settings, then come back.",
            Text::InstallerReady => {
                "Android's installer is ready. Confirm there to finish updating."
            }
            Text::InstallerFailed => "Could not start Android's installer.",
            Text::Restarting => "Restarting Nova to finish the update…",
            Text::StartFailed => "Could not start the update. Try again.",
            Text::Updated => "Nova was updated. Restart to use the new version.",
        })
        .to_string()
    }

    fn progress_text(&self, done: u64, total: u64) -> String {
        text::update_download_progress(done, total)
    }

    fn open_url(&self, url: &str) {
        if let Err(error) = crate::player::open_browser(url) {
            eprintln!("nova: could not open release: {error}");
        }
    }

    fn quit(&self) {
        let _ = slint::quit_event_loop();
    }
}

pub(super) fn install(app: &AppWindow) -> slint::Timer {
    let updater = Updater::new(product(), NovaHost { app: app.as_weak() });
    app.set_update_in_app(updater.in_app());
    app.set_update_checks_enabled(true);
    app.set_update_is_development(!crate::version::is_release());
    let u = updater.clone();
    app.on_update_check_requested(move || u.check(true));
    let u = updater.clone();
    app.on_update_automatic_changed(move |enabled| u.set_automatic(enabled));
    let u = updater.clone();
    app.on_update_beta_changed(move |enabled| u.set_beta(enabled));
    let u = updater.clone();
    app.on_update_release_requested(move || u.release_requested());
    let u = updater.clone();
    app.on_update_dialog_action(move |index| u.dialog_action(index));
    let timer = slint::Timer::default();
    // Owned by run(), never Android's headless sync service. Fast enough for
    // download progress; checks and notices run once a second inside `tick`.
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || updater.tick(),
    );
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nova_downloads_only_its_own_release_files() {
        let product = product();
        assert_eq!(
            product.download_prefix(),
            "https://github.com/misobarisic/nova/releases/download/"
        );
        assert!(nova_update::assets::apk_newer_than(
            &product,
            "Nova-Android-universal-999.0.0.apk",
            "0.0.1"
        ));
        assert!(!nova_update::assets::apk_newer_than(
            &product,
            "Nova-Reader-Android-universal-999.0.0.apk",
            "0.0.1"
        ));
    }
}
