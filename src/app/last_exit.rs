//! Why Nova last closed on Android, for About ("Last time Nova closed").
//!
//! Android 11 and later keep a reason for every process death
//! (`ActivityManager.getHistoricalProcessExitReasons`). Older versions say
//! nothing, so a small `session.json` exists only while Nova is in front (or
//! playing in picture-in-picture): finding one at the next start means the
//! process died there. Either way the finding goes to `last-exit.json`, with
//! the panic message when one was written just before, and into the saved log.
//!
//! About shows it for [`RECENT`] only. Device-local, never synced.
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// How long About keeps mentioning a death.
const RECENT: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// A panic this close to the death is taken as its message.
const PANIC_WINDOW_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cause {
    /// A crash in Nova or in a library it uses.
    Crash,
    /// Android stopped it for not responding.
    NotResponding,
    /// Android took the memory back.
    Memory,
    /// Android killed it without naming memory.
    Killed,
    /// Died in front on a version that keeps no reason.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LastExit {
    /// Unix milliseconds.
    pub at: u64,
    pub cause: Cause,
    /// Untranslated facts for a report ("signal 11 · 412 MB in use").
    #[serde(default)]
    pub detail: String,
    /// The panic written just before, if any.
    #[serde(default)]
    pub error: String,
}

/// Present on disk only while Nova is in front.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Session {
    /// Unix milliseconds at the last return to the front.
    at: u64,
    /// Milliseconds since the device booted, at the same moment.
    uptime: u64,
    #[serde(default)]
    low_memory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Panic {
    at: u64,
    message: String,
}

/// One `ApplicationExitInfo`.
#[derive(Clone, Debug, Default)]
struct Reported {
    at: u64,
    reason: i32,
    status: i32,
    importance: i32,
    /// Resident memory in KiB.
    rss_kb: u64,
    description: String,
}

impl Reported {
    /// `None` for the ordinary ends: swiped away, updated, stopped by the
    /// user, or reclaimed while in the background.
    fn into_exit(self) -> Option<LastExit> {
        // RunningAppProcessInfo: foreground 100, foreground service 125,
        // visible (picture-in-picture) 200.
        let in_use = self.importance <= 200;
        let cause = match self.reason {
            // REASON_CRASH, REASON_CRASH_NATIVE, REASON_INITIALIZATION_FAILURE
            4 | 5 | 7 => Cause::Crash,
            // REASON_ANR
            6 => Cause::NotResponding,
            // REASON_LOW_MEMORY
            3 if in_use => Cause::Memory,
            // REASON_SIGNALED, REASON_EXCESSIVE_RESOURCE_USAGE
            2 | 9 if in_use => Cause::Killed,
            _ => return None,
        };
        let mut detail = Vec::new();
        if matches!(self.reason, 2 | 5) && self.status > 0 {
            detail.push(format!("signal {}", self.status));
        }
        if self.rss_kb > 0 {
            detail.push(format!("{} MB in use", self.rss_kb / 1024));
        }
        let description = self.description.trim();
        if !description.is_empty() {
            detail.push(description.chars().take(200).collect());
        }
        Some(LastExit {
            at: self.at,
            cause,
            detail: detail.join(" · "),
            error: String::new(),
        })
    }
}

impl Session {
    /// The device restarted since: wall clock and uptime moved apart. Also
    /// true after a clock change, where the truth is unknown.
    fn rebooted(&self, now: u64, uptime: u64) -> bool {
        let wall = now as i128 - self.at as i128;
        let up = uptime as i128 - self.uptime as i128;
        (wall - up).abs() > 60_000
    }

    /// `last_log`: when the saved log was last written, the closest thing to
    /// a time of death.
    fn into_exit(self, last_log: Option<u64>) -> LastExit {
        LastExit {
            at: last_log.unwrap_or(0).max(self.at),
            cause: if self.low_memory {
                Cause::Memory
            } else {
                Cause::Unknown
            },
            detail: String::new(),
            error: String::new(),
        }
    }
}

/// Add the panic message if it belongs to this death.
fn with_panic(mut exit: LastExit, panic: Option<Panic>) -> LastExit {
    if let Some(panic) = panic
        && panic.at.abs_diff(exit.at) <= PANIC_WINDOW_MS
    {
        exit.error = panic.message;
        if exit.cause == Cause::Unknown {
            exit.cause = Cause::Crash;
        }
    }
    exit
}

fn is_recent(exit: &LastExit, now: u64) -> bool {
    // A clock set back since then must not hide it: treat the future as now.
    now.saturating_sub(exit.at) <= RECENT.as_millis() as u64
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[cfg(target_os = "android")]
pub(crate) use device::*;

#[cfg(target_os = "android")]
mod device {
    use super::super::{AppWindow, android_bg, text};
    use super::*;
    use jni::objects::{JObject, JString, JValue};
    use std::path::PathBuf;
    use std::sync::{Mutex, Once, OnceLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Known once the data dir is: the panic hook writes here directly, since
    /// an abort right after it loses the buffered log.
    static PANIC_FILE: OnceLock<PathBuf> = OnceLock::new();
    /// This process's marker while in front; only on versions without reasons.
    static SESSION: Mutex<Option<Session>> = Mutex::new(None);
    static MARKERS: OnceLock<bool> = OnceLock::new();
    static LAST: Mutex<Option<LastExit>> = Mutex::new(None);

    fn dir() -> PathBuf {
        nova_config::app_data_dir()
    }

    fn millis(time: SystemTime) -> u64 {
        time.duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }

    fn write<T: Serialize>(name: &str, value: &T) {
        if let Ok(bytes) = serde_json::to_vec(value) {
            let _ = std::fs::write(dir().join(name), bytes);
        }
    }

    fn sdk() -> i32 {
        android_bg::with_app_context(|env, _| {
            env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?
                .i()
        })
        .unwrap_or(0)
    }

    fn uptime() -> Option<u64> {
        android_bg::with_app_context(|env, _| {
            env.call_static_method("android/os/SystemClock", "elapsedRealtime", "()J", &[])?
                .j()
        })
        .map(|ms| ms.max(0) as u64)
    }

    /// Settle how the previous process ended. Runs once per process, after the
    /// app context is known and before the saved log is opened (its last write
    /// dates the death on old Android versions).
    pub(crate) fn begin() {
        static BEGIN: Once = Once::new();
        BEGIN.call_once(|| {
            let _ = PANIC_FILE.set(dir().join("last-panic.json"));
            let marker = dir().join("session.json");
            let session: Option<Session> = read(&marker);
            let _ = std::fs::remove_file(&marker);
            // 30 is Android 11; 0 means the version is unknown.
            let sdk = sdk();
            let _ = MARKERS.set((1..30).contains(&sdk));
            if sdk >= 30 {
                // A binder call that can take a moment; nothing waits for it.
                let _ = std::thread::Builder::new()
                    .name("nova-last-exit".into())
                    .spawn(|| settle(reported()));
                return;
            }
            let last_log = std::fs::metadata(crate::log_file::path())
                .and_then(|meta| meta.modified())
                .ok()
                .map(millis);
            let now = millis(SystemTime::now());
            settle(
                session
                    .filter(|session| uptime().is_some_and(|up| !session.rebooted(now, up)))
                    .map(|session| session.into_exit(last_log)),
            );
        });
    }

    /// Keep a newly found death, or the one already on file.
    fn settle(found: Option<LastExit>) {
        let saved: Option<LastExit> = read(&dir().join("last-exit.json"));
        let exit = match (found, saved) {
            // Android lists the same death at every start; the saved copy
            // still has its panic message.
            (Some(found), Some(saved)) if found.at == saved.at => Some(saved),
            (Some(found), _) => {
                let exit = with_panic(found, PANIC_FILE.get().and_then(|path| read(path)));
                write("last-exit.json", &exit);
                tracing::warn!(
                    cause = ?exit.cause,
                    at = exit.at,
                    detail = %exit.detail,
                    error = %exit.error,
                    "the previous session ended unexpectedly"
                );
                Some(exit)
            }
            (None, saved) => saved,
        };
        *LAST.lock().unwrap() = exit;
    }

    /// The newest unexpected death Android has on record.
    fn reported() -> Option<LastExit> {
        android_bg::with_app_context(|env, raw| {
            // SAFETY: the retained application context outlives the call.
            let context = unsafe { JObject::from_raw(raw) };
            let name = env.new_string("activity")?;
            let manager = env
                .call_method(
                    &context,
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let list = env
                .call_method(
                    &manager,
                    "getHistoricalProcessExitReasons",
                    "(Ljava/lang/String;II)Ljava/util/List;",
                    &[
                        JValue::Object(&JObject::null()),
                        JValue::Int(0),
                        JValue::Int(8),
                    ],
                )?
                .l()?;
            let count = env.call_method(&list, "size", "()I", &[])?.i()?;
            // Newest first.
            for index in 0..count {
                let info = env
                    .call_method(&list, "get", "(I)Ljava/lang/Object;", &[JValue::Int(index)])?
                    .l()?;
                let description = env
                    .call_method(&info, "getDescription", "()Ljava/lang/String;", &[])?
                    .l()?;
                let description: String = if description.is_null() {
                    String::new()
                } else {
                    env.get_string(&JString::from(description))?.into()
                };
                let report = Reported {
                    at: env
                        .call_method(&info, "getTimestamp", "()J", &[])?
                        .j()?
                        .max(0) as u64,
                    reason: env.call_method(&info, "getReason", "()I", &[])?.i()?,
                    status: env.call_method(&info, "getStatus", "()I", &[])?.i()?,
                    importance: env.call_method(&info, "getImportance", "()I", &[])?.i()?,
                    rss_kb: env.call_method(&info, "getRss", "()J", &[])?.j()?.max(0) as u64,
                    description,
                };
                if let Some(exit) = report.into_exit() {
                    return Ok(Some(exit));
                }
            }
            Ok(None)
        })
        .flatten()
    }

    /// Nova came to the front, or left it for good (not into
    /// picture-in-picture, where it is still playing).
    pub(crate) fn in_front(front: bool) {
        if MARKERS.get() != Some(&true) {
            return;
        }
        let mut session = SESSION.lock().unwrap();
        if !front {
            if session.take().is_some() {
                let _ = std::fs::remove_file(dir().join("session.json"));
            }
            return;
        }
        let Some(uptime) = uptime() else { return };
        let next = Session {
            at: millis(SystemTime::now()),
            uptime,
            low_memory: false,
        };
        write("session.json", &next);
        *session = Some(next);
    }

    /// Android warned that the whole device is short of memory.
    pub(crate) fn low_memory() {
        tracing::warn!("Android reports low memory");
        if let Some(session) = SESSION.lock().unwrap().as_mut()
            && !session.low_memory
        {
            session.low_memory = true;
            write("session.json", session);
        }
    }

    /// From the panic hook. The first message wins: the panics that follow it
    /// within seconds are its consequences.
    pub(crate) fn note_panic(message: &str) {
        static WRITTEN: Mutex<u64> = Mutex::new(0);
        let Some(path) = PANIC_FILE.get() else { return };
        // Never block or panic inside the hook.
        let Ok(mut written) = WRITTEN.try_lock() else {
            return;
        };
        let at = millis(SystemTime::now());
        if *written != 0 && at.abs_diff(*written) < PANIC_WINDOW_MS {
            return;
        }
        *written = at;
        let panic = Panic {
            at,
            message: message.chars().take(600).collect(),
        };
        if let Ok(bytes) = serde_json::to_vec(&panic) {
            let _ = std::fs::write(path, bytes);
        }
    }

    /// Fill About's entry, or clear it once the death is no longer recent.
    pub(crate) fn publish(app: &AppWindow) {
        let now = millis(SystemTime::now());
        let exit = LAST
            .lock()
            .unwrap()
            .clone()
            .filter(|exit| is_recent(exit, now));
        let (title, detail) = exit.map_or_else(Default::default, |exit| {
            let title = match exit.cause {
                Cause::Crash => "Nova crashed",
                Cause::NotResponding => "Nova stopped responding",
                Cause::Memory => "The device ran low on memory",
                Cause::Killed => "Android closed Nova",
                Cause::Unknown => "Nova closed unexpectedly",
            };
            let mut lines = vec![text::ago(now.saturating_sub(exit.at) / 1000)];
            lines.extend(
                [exit.detail, exit.error]
                    .into_iter()
                    .filter(|s| !s.is_empty()),
            );
            (text::tr(title).to_owned(), lines.join("\n"))
        });
        app.set_last_exit_title(title.into());
        app.set_last_exit_detail(detail.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(reason: i32, importance: i32) -> Option<Cause> {
        Reported {
            reason,
            importance,
            ..Reported::default()
        }
        .into_exit()
        .map(|exit| exit.cause)
    }

    #[test]
    fn only_unexpected_deaths_are_kept() {
        // Crashes and hangs count wherever they happen.
        assert_eq!(report(4, 400), Some(Cause::Crash));
        assert_eq!(report(5, 100), Some(Cause::Crash));
        assert_eq!(report(6, 100), Some(Cause::NotResponding));
        // A kill counts in front, not while Nova sits in the background.
        assert_eq!(report(3, 100), Some(Cause::Memory));
        assert_eq!(report(2, 200), Some(Cause::Killed));
        assert_eq!(report(3, 400), None);
        assert_eq!(report(2, 400), None);
        // Exit, user stop, swipe, app update.
        for reason in [1, 10, 11, 16] {
            assert_eq!(report(reason, 100), None);
        }
    }

    #[test]
    fn details_name_the_signal_and_memory() {
        let exit = Reported {
            reason: 5,
            status: 11,
            rss_kb: 412 * 1024,
            description: "crash".into(),
            ..Reported::default()
        }
        .into_exit()
        .unwrap();
        assert_eq!(exit.detail, "signal 11 · 412 MB in use · crash");
    }

    #[test]
    fn a_restarted_device_is_not_a_death() {
        let session = Session {
            at: 1_000_000,
            uptime: 500_000,
            low_memory: false,
        };
        assert!(!session.rebooted(1_600_000, 1_100_000));
        assert!(session.rebooted(1_600_000, 20_000));
        // Booted long ago enough for the uptime to pass the old one.
        assert!(session.rebooted(90_000_000, 600_000));
    }

    #[test]
    fn old_android_dates_the_death_by_the_log_and_names_memory() {
        let session = Session {
            at: 1_000,
            uptime: 0,
            low_memory: false,
        };
        let exit = session.clone().into_exit(Some(9_000));
        assert_eq!((exit.at, exit.cause), (9_000, Cause::Unknown));
        let exit = Session {
            low_memory: true,
            ..session
        }
        .into_exit(None);
        assert_eq!((exit.at, exit.cause), (1_000, Cause::Memory));
    }

    #[test]
    fn only_a_panic_at_the_time_of_death_is_attached() {
        let exit = LastExit {
            at: 100_000,
            cause: Cause::Unknown,
            detail: String::new(),
            error: String::new(),
        };
        let panic = |at| {
            Some(Panic {
                at,
                message: "boom".into(),
            })
        };
        let near = with_panic(exit.clone(), panic(99_000));
        assert_eq!((near.cause, near.error.as_str()), (Cause::Crash, "boom"));
        assert_eq!(with_panic(exit.clone(), panic(10_000)), exit);
        assert_eq!(with_panic(exit.clone(), None), exit);
    }

    #[test]
    fn a_death_is_mentioned_for_three_days() {
        let exit = LastExit {
            at: 1_000,
            cause: Cause::Crash,
            detail: String::new(),
            error: String::new(),
        };
        let day = 24 * 60 * 60 * 1000;
        assert!(is_recent(&exit, 1_000 + 3 * day));
        assert!(!is_recent(&exit, 1_001 + 3 * day));
        // The clock moved back since.
        assert!(is_recent(&exit, 0));
    }

    #[test]
    fn unreadable_files_read_as_nothing() {
        assert_eq!(
            read::<Session>(Path::new("/nonexistent/session.json")),
            None
        );
    }
}
