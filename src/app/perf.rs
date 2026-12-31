//! Opt-in, payload-free UI timing through the existing tracing subscriber.
//! The timers always run: a step slow enough to make a frame late during
//! playback, or to freeze the pages otherwise, is named in the saved log.
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static RUN_ID: LazyLock<String> = LazyLock::new(|| {
    std::env::var("NOVA_PERF_RUN_ID")
        .ok()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
        .unwrap_or_else(|| "unassigned".into())
});

pub(super) fn enabled() -> bool {
    tracing::enabled!(target: "nova_perf", tracing::Level::DEBUG)
}

/// About one film frame: the UI thread draws the video, so a longer step can
/// show up as a dropped frame.
const SLOW: Duration = Duration::from_millis(40);
/// Outside playback: long enough to feel like a freeze (a missed touch or a
/// stuck scroll), short enough to catch the step that caused it.
const FREEZE: Duration = Duration::from_millis(250);
/// One line per step this often, however slow it stays. Shorter than the
/// 30 s progress save, whose work would otherwise be named every other time.
const REPORT_EVERY: Duration = Duration::from_secs(10);
static PLAYING: AtomicBool = AtomicBool::new(false);
static REPORTED: LazyLock<Mutex<HashMap<&'static str, Instant>>> = LazyLock::new(Mutex::default);
/// The same for work posted to the UI thread, by where it was posted from.
static POSTED: LazyLock<Mutex<HashMap<(&'static str, u32), Instant>>> =
    LazyLock::new(Mutex::default);

/// Frames are being shown right now.
pub(super) fn set_playing(playing: bool) {
    PLAYING.store(playing, Ordering::Relaxed);
}

pub(super) fn playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
}

/// Run work a worker posted to the UI thread. The 250 ms tick only sees such
/// work as its own lateness ("ui.other_work"); this names where it came from.
pub(super) fn posted(from: &'static std::panic::Location<'static>, work: impl FnOnce()) {
    let start = Instant::now();
    work();
    let took = start.elapsed();
    let playing = playing();
    if took >= if playing { SLOW } else { FREEZE }
        && due(
            &mut POSTED.lock().unwrap(),
            (from.file(), from.line()),
            Instant::now(),
        )
    {
        tracing::info!(
            operation = "ui.posted",
            from = %from,
            took_ms = took.as_millis() as u64,
            playing,
            "slow step"
        );
    }
}

fn due<K: std::hash::Hash + Eq>(
    reported: &mut HashMap<K, Instant>,
    operation: K,
    now: Instant,
) -> bool {
    let due = reported
        .get(&operation)
        .is_none_or(|last| now.duration_since(*last) >= REPORT_EVERY);
    if due {
        reported.insert(operation, now);
    }
    due
}

/// Note that `operation` kept the UI thread for `took`.
pub(super) fn note_slow(operation: &'static str, took: Duration) {
    let playing = PLAYING.load(Ordering::Relaxed);
    if took >= if playing { SLOW } else { FREEZE }
        && due(&mut REPORTED.lock().unwrap(), operation, Instant::now())
    {
        tracing::info!(
            operation,
            took_ms = took.as_millis() as u64,
            playing,
            "slow step"
        );
    }
}

pub(super) struct Timer {
    operation: &'static str,
    start: Option<Instant>,
}

impl Timer {
    pub(super) fn new(operation: &'static str) -> Self {
        Self::with_clock(operation, true, Instant::now)
    }

    fn with_clock(operation: &'static str, enabled: bool, now: impl FnOnce() -> Instant) -> Self {
        Self {
            operation,
            start: enabled.then(now),
        }
    }

    fn elapsed_us(&self) -> Option<u64> {
        self.start.map(|start| micros(start.elapsed()))
    }
}

fn micros(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            note_slow(self.operation, start.elapsed());
        }
        if let Some(elapsed_us) = self.elapsed_us() {
            tracing::debug!(target: "nova_perf", run_id = RUN_ID.as_str(),
                operation = self.operation, elapsed_us, "perf sample");
        }
    }
}

/// One instance per AppWindow; render completion is not display presentation.
#[derive(Default)]
pub(super) struct WindowStartup {
    entry: Option<Instant>,
    last_render: Option<Instant>,
    first_render: bool,
    useful_rows: bool,
}

impl WindowStartup {
    pub(super) fn app_entry() -> Self {
        let entry = enabled().then(Instant::now);
        if entry.is_some() {
            tracing::debug!(target: "nova_perf", run_id = RUN_ID.as_str(),
                operation = "startup.app_entry", "perf marker");
        }
        Self {
            entry,
            ..Self::default()
        }
    }

    pub(super) fn after_render(&mut self) {
        let Some(entry) = self.entry else { return };
        let now = Instant::now();
        if !std::mem::replace(&mut self.first_render, true) {
            tracing::debug!(target: "nova_perf", run_id = RUN_ID.as_str(),
                operation = "startup.first_completed_render", elapsed_us = micros(now.duration_since(entry)),
                "perf marker");
        }
        if let Some(previous) = self.last_render.replace(now) {
            tracing::debug!(target: "nova_perf", run_id = RUN_ID.as_str(),
                operation = "render.completion_interval", elapsed_us = micros(now.duration_since(previous)),
                "perf sample");
        }
    }

    pub(super) fn needs_rows(&self) -> bool {
        self.entry.is_some() && !self.useful_rows
    }

    pub(super) fn observe_rows(&mut self, rows: usize) {
        if rows > 0 && self.needs_rows() {
            self.useful_rows = true;
            tracing::debug!(target: "nova_perf", run_id = RUN_ID.as_str(),
                operation = "startup.first_useful_rows_observed", rows,
                elapsed_us = micros(self.entry.unwrap().elapsed()), "perf marker");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_does_not_read_clock() {
        let timer = Timer::with_clock("test.disabled", false, || panic!("disabled clock read"));
        assert!(timer.start.is_none());
        assert!(timer.elapsed_us().is_none());
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            // Slow steps reach the app log without tracing, so timers still
            // run; only the startup markers are for tracing alone.
            assert!(Timer::new("test.disabled_subscriber").start.is_some());
            assert!(WindowStartup::app_entry().entry.is_none());
        });
        let mut startup = WindowStartup::default();
        startup.after_render();
        startup.observe_rows(10);
        assert!(!startup.first_render);
        assert!(!startup.useful_rows);
    }

    #[test]
    fn a_slow_step_is_reported_once_per_period() {
        let mut reported = HashMap::new();
        let start = Instant::now();
        assert!(due(&mut reported, "test.slow", start));
        assert!(!due(&mut reported, "test.slow", start + REPORT_EVERY / 2));
        assert!(due(&mut reported, "test.other", start + REPORT_EVERY / 2));
        assert!(due(&mut reported, "test.slow", start + REPORT_EVERY));
    }

    #[test]
    fn deliberately_blocked_operation_has_measurable_duration() {
        let timer = Timer::with_clock("test.blocked", true, Instant::now);
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(timer.elapsed_us().unwrap() >= 5_000);
        // Dropping it would register the event while nothing listens on this
        // thread, which tracing can cache for the test running beside it.
        std::mem::forget(timer);
    }

    #[derive(Clone)]
    struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn enabled_events_group_by_operation_and_run_and_render_once() {
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = Buffer(bytes.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter("nova_perf=debug")
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let mut startup = WindowStartup::app_entry();
            startup.after_render();
            startup.after_render();
            startup.observe_rows(0);
            startup.observe_rows(3);
            startup.observe_rows(4);
            let _timer = Timer::new("test.enabled");
            std::thread::sleep(std::time::Duration::from_millis(5));
        });
        let output = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert_eq!(output.matches("startup.app_entry").count(), 1);
        assert_eq!(output.matches("startup.first_completed_render").count(), 1);
        assert_eq!(output.matches("render.completion_interval").count(), 1);
        assert_eq!(
            output.matches("startup.first_useful_rows_observed").count(),
            1
        );
        assert!(output.contains("test.enabled"));
        assert!(output.lines().all(|line| line.contains("run_id=")));
    }

    #[test]
    fn startup_markers_are_once_per_window_and_ignore_empty_rows() {
        let mut startup = WindowStartup {
            entry: Some(Instant::now()),
            ..Default::default()
        };
        startup.after_render();
        let first = startup.last_render;
        startup.after_render();
        assert!(startup.first_render);
        assert!(startup.last_render >= first);
        startup.observe_rows(0);
        assert!(startup.needs_rows());
        startup.observe_rows(3);
        assert!(!startup.needs_rows());
        startup.observe_rows(4);
        assert!(startup.useful_rows);
        assert!(!WindowStartup::default().first_render);
    }
}

/// Splits one slow UI-thread step into its parts. Logs a single line with
/// every lap when the whole step took at least `SLOW` during playback (and at
/// most once per `REPORT_EVERY`); costs two clock reads per lap otherwise.
pub(super) struct Laps {
    operation: &'static str,
    start: Instant,
    last: Instant,
    parts: Vec<(&'static str, Duration)>,
}

impl Laps {
    pub(super) fn new(operation: &'static str) -> Self {
        let now = Instant::now();
        Self {
            operation,
            start: now,
            last: now,
            parts: Vec::new(),
        }
    }

    pub(super) fn lap(&mut self, part: &'static str) {
        let now = Instant::now();
        self.parts.push((part, now - self.last));
        self.last = now;
    }
}

impl Drop for Laps {
    fn drop(&mut self) {
        let took = self.start.elapsed();
        if took < SLOW
            || !PLAYING.load(Ordering::Relaxed)
            || !due(&mut SPLIT.lock().unwrap(), self.operation, Instant::now())
        {
            return;
        }
        let rest = self.last.elapsed();
        let parts = self
            .parts
            .iter()
            .map(|(part, took)| format!("{part}={}ms", took.as_millis()))
            .chain(std::iter::once(format!("rest={}ms", rest.as_millis())))
            .collect::<Vec<_>>()
            .join(" ");
        tracing::info!(
            operation = self.operation,
            took_ms = took.as_millis() as u64,
            parts = %parts,
            "slow step split"
        );
    }
}

static SPLIT: LazyLock<Mutex<HashMap<&'static str, Instant>>> = LazyLock::new(Mutex::default);
