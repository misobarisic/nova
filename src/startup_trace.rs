//! Cold-start timeline: milliseconds since the process started at each startup
//! milestone, so a slow launch can be split into "before our code ran"
//! (zygote/exec, `System.loadLibrary`, relocations), synchronous bootstrap on
//! the UI thread, first frame, and the Home rows arriving from cache and from
//! the network.
//!
//! Enabled on desktop with `NOVA_STARTUP_TRACE=1` (lines go to stderr). Android
//! has no practical way to pass an environment variable to an Activity, so the
//! timeline is always on there and goes to logcat under the `NovaStartup` tag at
//! debug priority: about twenty lines per process, once.
//!
//! Each milestone is printed at most once, and nothing is printed after the
//! startup window, so later Home refreshes or profile switches do not pollute
//! the timeline.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Milestones after this are no longer "startup".
const HORIZON: Duration = Duration::from_secs(90);

struct Origin {
    /// First call into our code (`main` / `android_main`).
    at: Instant,
    /// Process age at `at`, from the kernel's process start time.
    /// `None` where it cannot be read (Windows).
    age_ms: Option<f64>,
}

static ORIGIN: OnceLock<Origin> = OnceLock::new();
static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        cfg!(target_os = "android")
            || std::env::var("NOVA_STARTUP_TRACE").is_ok_and(|v| !v.is_empty() && v != "0")
    })
}

/// Record the origin at the first entry into Rust and print how long the
/// process existed before it. Later calls only add a milestone.
pub fn begin(entry: &'static str) {
    if !enabled() {
        return;
    }
    let mut first = false;
    let origin = ORIGIN.get_or_init(|| {
        first = true;
        Origin {
            at: Instant::now(),
            age_ms: process_age_ms(),
        }
    });
    if first {
        match origin.age_ms {
            Some(age) => emit(&format!(
                "startup {age:8.1} ms  {entry} (process age when Rust started: exec/zygote, library load, relocations)"
            )),
            None => emit(&format!(
                "startup        ? ms  {entry} (process age unknown; later times are since this point)"
            )),
        }
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(entry);
    } else {
        mark(entry);
    }
}

fn now_ms(origin: &Origin) -> Option<f64> {
    let since = origin.at.elapsed();
    (since <= HORIZON).then(|| origin.age_ms.unwrap_or(0.0) + since.as_secs_f64() * 1000.0)
}

/// Print a milestone once.
pub fn mark(name: &'static str) {
    mark_with(name, "");
}

/// Print a milestone once with a short detail (counts, sources).
pub fn mark_with(name: &'static str, detail: impl std::fmt::Display) {
    if !enabled() {
        return;
    }
    let Some(origin) = ORIGIN.get() else { return };
    let Some(ms) = now_ms(origin) else { return };
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.contains(&name) {
            return;
        }
        seen.push(name);
    }
    let detail = detail.to_string();
    if detail.is_empty() {
        emit(&format!("startup {ms:8.1} ms  {name}"));
    } else {
        emit(&format!("startup {ms:8.1} ms  {name} ({detail})"));
    }
}

/// Time a synchronous startup section; prints its duration when dropped.
#[must_use]
pub fn section(name: &'static str) -> Section {
    Section {
        name,
        start: (enabled() && ORIGIN.get().is_some()).then(Instant::now),
    }
}

pub struct Section {
    name: &'static str,
    start: Option<Instant>,
}

impl Drop for Section {
    fn drop(&mut self) {
        let Some(start) = self.start else { return };
        let Some(origin) = ORIGIN.get() else { return };
        let Some(ms) = now_ms(origin) else { return };
        let took = start.elapsed().as_secs_f64() * 1000.0;
        emit(&format!(
            "startup {ms:8.1} ms    {:<28} took {took:7.1} ms",
            self.name
        ));
    }
}

/// Process age from the kernel: `/proc/self/stat` field 22 is the start time in
/// clock ticks since boot (USER_HZ, 100 on every Linux/Android ABI), and
/// `/proc/uptime` is seconds since boot on the same boot-time clock. Both have
/// 10 ms resolution, which is fine for the "before Rust" slice.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn process_age_ms() -> Option<f64> {
    const USER_HZ: f64 = 100.0;
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The command name may contain spaces and parentheses; fields resume
    // after the last ')'. Field 3 (state) is the first one after it.
    let rest = &stat[stat.rfind(')')? + 1..];
    let start_ticks: f64 = rest.split_whitespace().nth(22 - 3)?.parse().ok()?;
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let uptime_s: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    let age = (uptime_s - start_ticks / USER_HZ) * 1000.0;
    (0.0..600_000.0).contains(&age).then_some(age)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn process_age_ms() -> Option<f64> {
    None
}

#[cfg(not(target_os = "android"))]
fn emit(line: &str) {
    eprintln!("{line}");
}

#[cfg(target_os = "android")]
fn emit(line: &str) {
    use std::ffi::{CString, c_char, c_int};
    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    let Ok(line) = CString::new(line.replace('\0', "\\0")) else {
        return;
    };
    // SAFETY: both strings are NUL-terminated and outlive the synchronous call.
    unsafe {
        __android_log_write(3, c"NovaStartup".as_ptr(), line.as_ptr());
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn process_age_is_readable_and_plausible() {
        let age = super::process_age_ms().expect("proc start time");
        assert!(age >= 0.0 && age < 600_000.0, "{age}");
    }
}
