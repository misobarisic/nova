//! Device-local update state. UI ownership stays on the event loop; only the
//! bounded HTTP request and JSON decoding run on the worker.
use super::*;
use nova_media::net::updates::{self as transport, Response};
use std::cell::{Cell, RefCell};

#[cfg(any(target_os = "android", windows, target_os = "linux", test))]
mod assets;
#[cfg(any(target_os = "android", windows, target_os = "linux"))]
mod install;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub(crate) use install::wait_for_previous_instance;

const KEY: &str = "updates:v1";
const DAY: u64 = 24 * 60 * 60;

/// One downloadable file of a release (only the APKs are kept).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(
    not(any(target_os = "android", windows, target_os = "linux", test)),
    allow(dead_code)
)]
struct Asset {
    name: String,
    /// The download URL. GitHub's API sends it as `browser_download_url`
    /// next to its own API `url`, so the response is read through
    /// [`GithubRelease`]; this struct is the cached form only.
    url: String,
    #[serde(default)]
    size: u64,
    /// `sha256:<hex>`, published by GitHub for assets uploaded since mid-2025.
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    /// Release notes, markdown; bounded before they are cached.
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// GitHub's release JSON as sent. Kept apart from the cached [`Release`]:
/// every real asset carries both `url` (the API URL) and
/// `browser_download_url`, and mapping both onto one field (an alias) makes
/// serde reject each response as a duplicate field, which failed every
/// update check in 0.0.68 to 0.0.71.
#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

impl GithubRelease {
    fn parse(body: &[u8]) -> serde_json::Result<Release> {
        let release: Self = serde_json::from_slice(body)?;
        Ok(Release {
            tag_name: release.tag_name,
            draft: release.draft,
            prerelease: release.prerelease,
            body: release.body,
            assets: release
                .assets
                .into_iter()
                .map(|asset| Asset {
                    name: asset.name,
                    url: asset.browser_download_url,
                    size: asset.size,
                    digest: asset.digest,
                })
                .collect(),
        })
    }
}

impl Release {
    fn version(&self) -> Option<semver::Version> {
        if self.draft || self.prerelease || self.tag_name.len() > 128 {
            return None;
        }
        let version =
            semver::Version::parse(self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name))
                .ok()?;
        version.pre.is_empty().then_some(version)
    }

    fn newer_than(&self, base: &str) -> bool {
        self.version()
            .zip(semver::Version::parse(base).ok())
            .is_some_and(|(latest, current)| latest.cmp_precedence(&current).is_gt())
    }

    /// Keeps the cached copy small: APK assets and a bounded body only.
    fn trimmed(mut self) -> Self {
        self.assets.retain(|a| {
            (a.name.ends_with(".apk") || a.name.ends_with(".zip") || a.name.ends_with(".AppImage"))
                && a.name.len() <= 128
                && a.url.len() <= 512
        });
        self.assets.truncate(8);
        if let Some(body) = &mut self.body
            && body.len() > 8 * 1024
        {
            let mut end = 8 * 1024;
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            body.truncate(end);
        }
        self
    }

    fn url(&self) -> Option<String> {
        // Only a parsed version can form the path; never open a server-supplied URL.
        self.version()?;
        Some(format!(
            "https://github.com/misobarisic/nova/releases/tag/{}",
            self.tag_name
        ))
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct LocalState {
    automatic: Option<bool>,
    next_check: u64,
    retry_at: u64,
    notice_after: u64,
    etag: Option<String>,
    release: Option<Release>,
    /// Tag the user chose to skip: no unprompted notice or dialog for it.
    skipped: Option<String>,
}

impl LocalState {
    fn automatic(&self) -> bool {
        self.automatic.unwrap_or(true)
    }

    fn is_skipped(&self) -> bool {
        matches!((&self.skipped, &self.release), (Some(skipped), Some(release)) if *skipped == release.tag_name)
    }

    fn due(&self, now: u64, manual: bool, is_release: bool) -> bool {
        now >= self.retry_at
            && (manual || (is_release && self.automatic() && now >= self.next_check))
    }
}

type CheckResult = Result<Option<(Release, Option<String>)>, transport::Error>;

/// Idle About status: a cached release only proves "up to date" once a check
/// succeeded this session (3 available, 2 up to date, 0 neutral).
fn idle_status(available: bool, has_release: bool, verified: bool) -> i32 {
    if available {
        3
    } else if has_release && verified {
        2
    } else {
        0
    }
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: RefCell<LocalState>,
    checking: Cell<bool>,
    /// A check succeeded this session; a cached release alone must not
    /// claim "up to date".
    verified: Cell<bool>,
    pending: RefCell<Option<(std::sync::mpsc::Receiver<CheckResult>, bool)>>,
    #[cfg(any(target_os = "android", windows, target_os = "linux"))]
    install: install::State,
}

impl Controller {
    fn save(&self) {
        if let Ok(json) = serde_json::to_string(&*self.state.borrow()) {
            storage::set_str(KEY, &json);
        }
    }

    fn publish(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let state = self.state.borrow();
        let available = state
            .release
            .as_ref()
            .is_some_and(|r| r.newer_than(crate::version::BASE));
        app.set_update_available(available);
        app.set_update_latest_version(
            state
                .release
                .as_ref()
                .map(|r| r.tag_name.as_str())
                .unwrap_or_default()
                .into(),
        );
        if !self.checking.get() {
            app.set_update_status(idle_status(
                available,
                state.release.is_some(),
                self.verified.get(),
            ));
        }
    }

    fn notice(self: &Rc<Self>, now: u64, manual: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let mut state = self.state.borrow_mut();
        if app.get_update_available()
            && (manual
                || (crate::version::is_release()
                    && state.automatic()
                    && !state.is_skipped()
                    && now >= state.notice_after))
        {
            state.notice_after = now.saturating_add(DAY);
            drop(state);
            self.save();
            #[cfg(any(target_os = "android", windows, target_os = "linux"))]
            if app.get_update_in_app() {
                // Android offers the update itself: straight to the dialog.
                self.open_dialog();
                return;
            }
            app.set_update_notice_visible(true);
        }
    }

    fn check(self: &Rc<Self>, manual: bool) {
        let now = now_secs();
        if self.checking.get() || !remote_playback::is_foreground() {
            return;
        }
        if !self
            .state
            .borrow()
            .due(now, manual, crate::version::is_release())
        {
            if manual && let Some(app) = self.app.upgrade() {
                app.set_update_status(5);
            }
            return;
        }
        self.checking.set(true);
        let Some(app) = self.app.upgrade() else {
            return;
        };
        app.set_update_status(1);
        let etag = {
            let mut state = self.state.borrow_mut();
            // Record attempts too, so offline restarts do not hammer GitHub.
            state.next_check = now.saturating_add(15 * 60);
            // A cached release without assets predates the installer: refetch it.
            state
                .etag
                .clone()
                .filter(|_| state.release.as_ref().is_some_and(|r| !r.assets.is_empty()))
        };
        self.save();
        // Workers send semantic state; the retained event-loop timer owns all
        // UI access, and dropping the window drops its receiver safely.
        let (tx, rx) = std::sync::mpsc::channel();
        *self.pending.borrow_mut() = Some((rx, manual));
        std::thread::spawn(move || {
            let result = transport::fetch_latest(etag.as_deref(), crate::version::BASE).and_then(
                |response| match response {
                    Response::Unchanged => Ok(None),
                    Response::Release { body, etag } => {
                        let release =
                            GithubRelease::parse(&body).map_err(|e| transport::Error {
                                message: e.to_string(),
                                retry_at: None,
                            })?;
                        if release.version().is_none() {
                            return Err(transport::Error {
                                message: "invalid stable release version".into(),
                                retry_at: None,
                            });
                        }
                        Ok(Some((release.trimmed(), etag)))
                    }
                },
            );
            let _ = tx.send(result);
        });
    }

    fn complete(self: &Rc<Self>) {
        let result = {
            let pending = self.pending.borrow();
            let Some((rx, manual)) = pending.as_ref() else {
                return;
            };
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => Err(transport::Error {
                    message: "update worker stopped".into(),
                    retry_at: None,
                }),
            };
            (result, *manual)
        };
        self.pending.borrow_mut().take();
        self.checking.set(false);
        let (result, manual) = result;
        let now = now_secs();
        match result {
            Ok(release) => {
                let mut state = self.state.borrow_mut();
                if let Some((release, etag)) = release {
                    state.release = Some(release);
                    state.etag = etag;
                }
                state.next_check = now.saturating_add(DAY);
                state.retry_at = 0;
                drop(state);
                self.verified.set(true);
                self.publish();
                self.notice(now, manual);
            }
            Err(error) => {
                eprintln!("nova: update check failed: {}", error.message);
                let mut state = self.state.borrow_mut();
                state.retry_at = error.retry_at.unwrap_or_default();
                state.next_check = state.next_check.max(state.retry_at);
                drop(state);
                if let Some(app) = self.app.upgrade() {
                    app.set_update_status(if error.retry_at.is_some() { 5 } else { 4 });
                }
            }
        }
        self.save();
    }
}

pub(super) fn install(app: &AppWindow) -> slint::Timer {
    let state = storage::get_str(KEY)
        .filter(|s| s.len() <= 48 * 1024)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        state: RefCell::new(state),
        checking: Cell::new(false),
        verified: Cell::new(false),
        pending: RefCell::new(None),
        #[cfg(any(target_os = "android", windows, target_os = "linux"))]
        install: Default::default(),
    });
    #[cfg(any(target_os = "android", windows, target_os = "linux"))]
    app.set_update_in_app(install::available());
    app.set_update_checks_enabled(true);
    app.set_update_is_development(!crate::version::is_release());
    app.set_update_automatic(controller.state.borrow().automatic());
    controller.publish();
    let c = controller.clone();
    app.on_update_check_requested(move || c.check(true));
    let c = controller.clone();
    app.on_update_automatic_changed(move |enabled| {
        c.state.borrow_mut().automatic = Some(enabled);
        if let Some(app) = c.app.upgrade() {
            app.set_update_automatic(enabled);
            if !enabled {
                app.set_update_notice_visible(false);
            }
        }
        c.save();
        if enabled {
            c.check(false);
        }
    });
    let c = controller.clone();
    app.on_update_release_requested(move || {
        #[cfg(any(target_os = "android", windows, target_os = "linux"))]
        if c.app.upgrade().is_some_and(|app| app.get_update_in_app())
            && c.state
                .borrow()
                .release
                .as_ref()
                .is_some_and(|r| r.newer_than(crate::version::BASE))
        {
            c.open_dialog();
            return;
        }
        let url = c
            .state
            .borrow()
            .release
            .as_ref()
            .filter(|r| r.newer_than(crate::version::BASE))
            .and_then(Release::url);
        if let Some(url) = url {
            if let Some(app) = c.app.upgrade() {
                app.set_update_notice_visible(false);
            }
            if let Err(error) = crate::player::open_browser(&url) {
                eprintln!("nova: could not open release: {error}");
            }
        }
    });
    #[cfg(any(target_os = "android", windows, target_os = "linux"))]
    {
        let c = controller.clone();
        app.on_update_dialog_action(move |index| c.dialog_action(index));
    }
    // Leftovers of an earlier update: the installed APK, a download that died
    // with its process.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    install::sweep();
    #[cfg(windows)]
    {
        // Leftovers of a finished update (`*.old`, the staging folder); the
        // swap helper may still be exiting, so wait a moment.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(10));
            if let Some(dir) = std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(PathBuf::from))
            {
                crate::self_update::cleanup(&dir);
            }
        });
    }
    let timer = slint::Timer::default();
    // This timer is owned by run(), never Android's headless sync service.
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            controller.complete();
            let Some(app) = controller.app.upgrade() else {
                return;
            };
            if !remote_playback::is_foreground()
                || app.get_player_open()
                || app.get_onboarding_visible()
            {
                return;
            }
            controller.notice(now_secs(), false);
            controller.check(false);
        },
    );
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            body: None,
            assets: Vec::new(),
        }
    }

    #[test]
    fn releases_compare_semantically_and_never_offer_downgrades() {
        assert!(release("v0.0.10").newer_than("0.0.9"));
        assert!(!release("v0.0.9").newer_than("0.0.10"));
        assert!(!release("v0.0.10+build.2").newer_than("0.0.10+build.1"));
        for tag in [
            "v0.0.11-beta.1",
            "latest",
            "../../evil",
            "https://example.com",
        ] {
            assert!(!release(tag).newer_than("0.0.10"));
            assert!(release(tag).url().is_none());
        }
        let mut draft = release("v9.0.0");
        draft.draft = true;
        assert!(!draft.newer_than("0.0.10"));
        let mut prerelease = release("v9.0.0");
        prerelease.prerelease = true;
        assert!(!prerelease.newer_than("0.0.10"));
    }

    #[test]
    fn github_release_json_parses_and_trims_to_apks() {
        // Real assets carry the API `url` beside `browser_download_url`.
        let json = r#"{"tag_name":"v0.0.68","draft":false,"prerelease":false,"body":null,
            "assets":[{"url":"https://api.github.com/repos/misobarisic/nova/releases/assets/1",
              "name":"Nova-Android-universal-0.0.68.apk","size":5,
              "browser_download_url":"https://github.com/misobarisic/nova/releases/download/v0.0.68/Nova-Android-universal-0.0.68.apk",
              "digest":"sha256:00"},
              {"url":"https://api.github.com/repos/misobarisic/nova/releases/assets/2",
               "name":"Nova.deb","size":1,"browser_download_url":"https://x/y"}]}"#;
        let release = GithubRelease::parse(json.as_bytes()).unwrap().trimmed();
        assert_eq!(release.assets.len(), 1);
        assert!(release.assets[0].url.starts_with("https://github.com/"));
        // The cached form round-trips through the `url` name.
        let again: Release =
            serde_json::from_str(&serde_json::to_string(&release).unwrap()).unwrap();
        assert_eq!(again.assets[0].url, release.assets[0].url);
    }

    #[test]
    fn the_published_v0_0_71_release_parses_with_every_asset() {
        // GitHub's own response for v0.0.71 (notes and uploader shortened).
        let body = include_bytes!("updates/testdata/release-v0.0.71.json");
        let release = GithubRelease::parse(body).unwrap();
        assert_eq!(release.version(), Some(semver::Version::new(0, 0, 71)));
        assert!(release.newer_than("0.0.69"));
        let release = release.trimmed();
        // Four APKs, the Windows zip and the AppImage; the .deb is dropped.
        assert_eq!(release.assets.len(), 6);
        for asset in &release.assets {
            assert!(
                asset
                    .url
                    .starts_with("https://github.com/misobarisic/nova/releases/download/v0.0.71/")
            );
            assert!(asset.size > 0);
            assert!(
                asset
                    .digest
                    .as_deref()
                    .is_some_and(|d| d.starts_with("sha256:") && d.len() == 71)
            );
        }
    }

    #[test]
    fn the_published_v0_0_71_release_offers_a_file_for_every_platform() {
        let body = include_bytes!("updates/testdata/release-v0.0.71.json");
        let assets = GithubRelease::parse(body).unwrap().trimmed().assets;
        let abis = |list: &[&str]| list.iter().map(|abi| abi.to_string()).collect::<Vec<_>>();
        let phone = assets::choose_asset(&assets, &abis(&["arm64-v8a", "armeabi-v7a"])).unwrap();
        assert_eq!(phone.name, "Nova-Android-arm64-v8a-0.0.71.apk");
        assert!(phone.sha256.is_some());
        let tv = assets::choose_asset(&assets, &abis(&["armeabi-v7a", "armeabi"])).unwrap();
        assert_eq!(tv.name, "Nova-Android-armeabi-v7a-0.0.71.apk");
        let other = assets::choose_asset(&assets, &abis(&["mips"])).unwrap();
        assert_eq!(other.name, "Nova-Android-universal-0.0.71.apk");
        let zip = assets::choose_windows_zip(&assets).unwrap();
        assert_eq!(zip.name, "Nova-Windows-x86_64-0.0.71.zip");
        assert!(zip.sha256.is_some());
        let appimage = assets::choose_appimage(&assets, "x86_64").unwrap();
        assert_eq!(appimage.name, "Nova-Linux-x86_64-0.0.71.AppImage");
    }

    #[test]
    fn a_skipped_version_stays_skipped_only_for_that_tag() {
        let mut state = LocalState {
            release: Some(release("v0.0.11")),
            skipped: Some("v0.0.11".into()),
            ..Default::default()
        };
        assert!(state.is_skipped());
        state.release = Some(release("v0.0.12"));
        assert!(!state.is_skipped());
    }

    #[test]
    fn automatic_checks_are_local_throttled_and_release_only() {
        let mut state = LocalState::default();
        assert!(state.due(100, false, true));
        assert!(!state.due(100, false, false));
        assert!(state.due(100, true, false));
        state.automatic = Some(false);
        assert!(!state.due(100, false, true));
        state.next_check = 500;
        assert!(state.due(100, true, false));
        state.retry_at = 200;
        assert!(!state.due(100, true, true));
        assert!(state.due(200, true, true));
    }
}

#[cfg(test)]
mod idle_status_tests {
    use super::idle_status;

    #[test]
    fn cached_release_is_not_up_to_date_before_a_check_this_session() {
        assert_eq!(idle_status(false, true, false), 0);
        assert_eq!(idle_status(false, true, true), 2);
        assert_eq!(idle_status(true, true, false), 3);
    }
}
