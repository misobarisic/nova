//! Settings → Advanced → Logs: shows the saved log's tail (`crate::log_file`)
//! and runs Copy, Share (Android share sheet) / Open folder (desktop), Save
//! to file (the whole log into the device's Download folder on Android, a
//! "Save as" dialog on desktop) and Clear. File reads and platform calls run on short-lived workers; results
//! come back through `invoke_from_event_loop`.
use crate::{AppWindow, LogsBridge};
use nova_ui::backend_text as text;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::time::Duration;

const MAX_LINES: usize = 500;
/// Shown characters per line. Each row is a wrapped monospace text that
/// Slint lays out on the UI thread; a dump or stack trace line of several
/// thousand characters made the page lag on a TV box. Copy and Share still
/// send the whole lines (`FULL`).
const SHOWN_CHARS: usize = 400;

thread_local! {
    /// The tail the page shows, uncut, for Copy and Share.
    static FULL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}
/// Share intents travel through Binder (about 1 MB per transaction).
#[cfg(target_os = "android")]
const SHARE_LIMIT: usize = 256 * 1024;

pub(super) fn install(app: &AppWindow) {
    let ui = app.global::<LogsBridge>();
    ui.set_share_is_android(cfg!(target_os = "android"));

    let weak = app.as_weak();
    ui.on_opened(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        ui.set_status("".into());
        ui.set_open(true);
        reload(&app);
    });

    let weak = app.as_weak();
    ui.on_closed(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        ui.set_open(false);
        // Drop the text: up to 500 lines need not outlive the page.
        ui.set_lines(ModelRc::default());
        FULL.with(|full| full.borrow_mut().clear());
        ui.set_status("".into());
        // The page owned focus; hand it back to Settings/More below.
        app.recover_back_focus();
    });

    let weak = app.as_weak();
    ui.on_copy(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        if ui.get_busy() {
            return;
        }
        let log = full_log();
        // Capture the platform target on the UI thread; helpers may block.
        let target = super::clipboard::prepare_copy();
        ui.set_busy(true);
        let weak = app.as_weak();
        spawn(&ui, "nova-log-copy", move || {
            let ok = target.and_then(|target| target.copy(&log)).is_ok();
            finish(
                weak,
                if ok {
                    "Log copied."
                } else {
                    "Could not copy the log."
                },
                false,
            );
        });
    });

    let weak = app.as_weak();
    ui.on_share(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        if ui.get_busy() {
            return;
        }
        #[cfg(target_os = "android")]
        {
            let mut log = full_log();
            if log.len() > SHARE_LIMIT {
                // Keep the newest end, cut at a line start.
                let mut cut = log.len() - SHARE_LIMIT;
                while !log.is_char_boundary(cut) {
                    cut += 1;
                }
                let cut = log[cut..].find('\n').map_or(cut, |i| cut + i + 1);
                log.drain(..cut);
            }
            let subject = text::tr("Nova log").to_string();
            ui.set_busy(true);
            let weak = app.as_weak();
            spawn(&ui, "nova-log-share", move || {
                let ok = crate::player::share_text(&subject, &log).is_ok();
                finish(
                    weak,
                    if ok { "" } else { "No app can share the log." },
                    false,
                );
            });
        }
        #[cfg(not(target_os = "android"))]
        {
            // Desktop "Open folder": the file manager shows nova.log and
            // nova.log.1, ready to attach or copy elsewhere.
            crate::log_file::flush();
            let dir = crate::log_file::dir();
            let _ = std::fs::create_dir_all(&dir);
            let shown = dir.display().to_string();
            match crate::player::open_browser(&shown) {
                Ok(()) => ui.set_status(text::logs_folder_opened(&shown).into()),
                Err(_) => ui.set_status(text::tr("Could not open the log folder.").into()),
            }
        }
    });

    let weak = app.as_weak();
    ui.on_save(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        if ui.get_busy() {
            return;
        }
        ui.set_busy(true);
        let weak = app.as_weak();
        spawn(&ui, "nova-log-save", move || {
            // The whole log (both files), not only the lines on screen.
            let log = match crate::log_file::whole() {
                Ok(log) => log,
                Err(_) => return finish(weak, "Could not read the log.", false),
            };
            let name = format!(
                "nova-log-{}.txt",
                chrono::Local::now().format("%Y%m%d-%H%M")
            );
            save_copy(name, log.into_bytes(), weak);
        });
    });

    let weak = app.as_weak();
    ui.on_clear(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        if ui.get_busy() {
            return;
        }
        ui.set_busy(true);
        let weak = app.as_weak();
        spawn(&ui, "nova-log-clear", move || {
            let ok = crate::log_file::clear().is_ok();
            finish(
                weak,
                if ok {
                    "Log cleared."
                } else {
                    "Could not clear the log."
                },
                true,
            );
        });
    });
}

/// Read the tail on a worker and publish it.
fn reload(app: &AppWindow) {
    let ui = app.global::<LogsBridge>();
    ui.set_busy(true);
    let weak = app.as_weak();
    spawn(&ui, "nova-log-read", move || {
        let result = crate::log_file::tail(MAX_LINES);
        let path = crate::log_file::path().display().to_string();
        // Split and cut here, off the UI thread.
        let shown = result
            .as_ref()
            .map(|log| log.lines().map(shown_line).collect::<Vec<SharedString>>())
            .map_err(|_| ());
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            let ui = app.global::<LogsBridge>();
            ui.set_busy(false);
            if !ui.get_open() {
                return;
            }
            let lines: Vec<SharedString> = match (result, shown) {
                (Ok(log), Ok(shown)) => {
                    FULL.with(|full| *full.borrow_mut() = log);
                    shown
                }
                _ => {
                    ui.set_status(text::tr("Could not read the log.").into());
                    Vec::new()
                }
            };
            ui.set_summary(text::logs_summary(lines.len(), &path).into());
            ui.set_lines(ModelRc::new(VecModel::from(lines)));
            ui.set_scroll_to_end(ui.get_scroll_to_end().wrapping_add(1));
        });
    });
}

/// Back on the UI thread: clear `busy`, show `status` (English key for
/// `text::tr`, "" for none) for a few seconds, optionally re-read the log.
fn finish(weak: slint::Weak<AppWindow>, status: &'static str, reload_after: bool) {
    show(
        weak,
        text::tr(status).to_string(),
        reload_after,
        Duration::from_secs(4),
    );
}

/// Where the saved copy went: shown long enough to note the path down.
#[cfg(target_os = "android")]
fn finish_with(weak: slint::Weak<AppWindow>, notice: String) {
    show(weak, notice, false, Duration::from_secs(15));
}

fn show(weak: slint::Weak<AppWindow>, notice: String, reload_after: bool, keep: Duration) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LogsBridge>();
        ui.set_busy(false);
        if !ui.get_open() {
            return;
        }
        let notice: SharedString = notice.into();
        ui.set_status(notice.clone());
        if reload_after {
            reload(&app);
        }
        if notice.is_empty() {
            return;
        }
        let weak = app.as_weak();
        slint::Timer::single_shot(keep, move || {
            if let Some(app) = weak.upgrade() {
                let ui = app.global::<LogsBridge>();
                if ui.get_status() == notice {
                    ui.set_status("".into());
                }
            }
        });
    });
}

fn full_log() -> String {
    FULL.with(|full| full.borrow().clone())
}

fn shown_line(line: &str) -> SharedString {
    match line.char_indices().nth(SHOWN_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]).into(),
        None => line.into(),
    }
}

/// Run `work` on a named worker; without one, `busy` is released at once.
fn spawn(ui: &LogsBridge<'_>, name: &str, work: impl FnOnce() + Send + 'static) {
    if std::thread::Builder::new()
        .name(name.into())
        .spawn(work)
        .is_err()
    {
        eprintln!("nova: could not start {name}");
        ui.set_busy(false);
    }
}

/// Android: straight into the device's storage (Download/Nova; the app's
/// shared folder before Android 10) with no picker, which many TV boxes lack.
#[cfg(target_os = "android")]
fn save_copy(name: String, bytes: Vec<u8>, weak: slint::Weak<AppWindow>) {
    match save_to_device(&name, &bytes) {
        Some(shown) => finish_with(weak, text::logs_saved_to(&shown)),
        None => finish(weak, "Could not save the log.", false),
    }
}

#[cfg(target_os = "android")]
fn save_to_device(name: &str, bytes: &[u8]) -> Option<String> {
    use jni::objects::{GlobalRef, JObject, JString, JValue};
    static CLASS: std::sync::OnceLock<GlobalRef> = std::sync::OnceLock::new();
    super::android_bg::with_app_context(|env, raw| {
        // Safety: the Application context outlives this call.
        // SAFETY: `raw` is the Application Context global reference that
        // nova-android keeps alive for the whole call.
        let context = unsafe { JObject::from_raw(raw) };
        let class =
            super::android_bg::app_class(env, &context, "dev.misob.nova.LogExport", &CLASS)?;
        let name = env.new_string(name)?;
        let data = env.byte_array_from_slice(bytes)?;
        let shown = env
            .call_static_method(
                &class,
                "save",
                "(Landroid/content/Context;Ljava/lang/String;[B)Ljava/lang/String;",
                &[
                    JValue::Object(&context),
                    JValue::Object(&name),
                    JValue::Object(&data),
                ],
            )?
            .l()?;
        let shown: String = env.get_string(&JString::from(shown))?.into();
        Ok(shown)
    })
}

/// Desktop: the system "Save as" dialog.
#[cfg(not(target_os = "android"))]
fn save_copy(name: String, bytes: Vec<u8>, weak: slint::Weak<AppWindow>) {
    super::documents::save(&name, "text/plain", bytes, move |result| match result {
        Ok(true) => finish(weak, "Log saved.", false),
        // The dialog was cancelled.
        Ok(false) => finish(weak, "", false),
        Err(error) => {
            tracing::warn!(%error, "saving the log failed");
            finish(weak, "Could not save the log.", false);
        }
    });
}
