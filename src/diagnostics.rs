//! Process-wide tracing setup shared by foreground and Android job-only starts.
//! Leaf crates emit events but never install a subscriber themselves.
use std::sync::OnceLock;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::prelude::*;

fn filter(value: &str) -> EnvFilter {
    // Environment filters are operator configuration, not payload matchers.
    EnvFilter::builder().with_regex(false).parse_lossy(value)
}

pub(crate) fn init() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let value = std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,nova_sync=info".into());
        // The original stderr even after `log_file` captures fd 2, so these
        // events do not reach the file twice.
        #[cfg(not(target_os = "android"))]
        let writer = crate::log_file::Console;
        #[cfg(target_os = "android")]
        let writer = android::Logcat;
        // Rust's default panic hook writes to stderr, which Android discards:
        // without this a crashing panic only leaves a bare SIGABRT in logcat.
        #[cfg(target_os = "android")]
        android::install_panic_logcat();
        // The saved log (Settings → Advanced → Logs) gets its own filter:
        // info and above plus RUST_LOG's directives. stderr/logcat keep theirs.
        let file_value = crate::log_file::directives(std::env::var("RUST_LOG").ok().as_deref());
        let console = fmt::layer()
            .with_ansi(false)
            .with_writer(writer)
            .with_filter(filter(&value));
        let file = fmt::layer()
            .with_ansi(false)
            .with_writer(crate::log_file::LogFile)
            .with_filter(filter(&file_value));
        // Respect an embedding application's existing global subscriber.
        let _ = tracing_subscriber::registry()
            .with(console)
            .with(file)
            .try_init();
    });
}

#[cfg(target_os = "android")]
mod android {
    use std::ffi::{CString, c_char, c_int};
    use std::io::{self, Write};
    use tracing::{Level, Metadata};
    use tracing_subscriber::fmt::MakeWriter;

    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    pub(super) struct Logcat;
    pub(super) struct Event {
        priority: c_int,
        bytes: Vec<u8>,
    }
    impl<'a> MakeWriter<'a> for Logcat {
        type Writer = Event;
        fn make_writer(&'a self) -> Event {
            Event {
                priority: 4,
                bytes: Vec::new(),
            }
        }
        fn make_writer_for(&'a self, metadata: &Metadata<'_>) -> Event {
            let priority = match *metadata.level() {
                Level::ERROR => 6,
                Level::WARN => 5,
                Level::INFO => 4,
                Level::DEBUG => 3,
                Level::TRACE => 2,
            };
            Event {
                priority,
                bytes: Vec::new(),
            }
        }
    }
    impl Write for Event {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Drop for Event {
        fn drop(&mut self) {
            // No Activity/stdout redirection is needed in a job-only process.
            write_lines(self.priority, &String::from_utf8_lossy(&self.bytes));
        }
    }

    /// Keep each line below logcat's limit, including on UTF-8 text.
    fn write_lines(priority: c_int, text: &str) {
        for line in text.lines() {
            let mut end = line.len().min(3500);
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            let Ok(line) = CString::new(line[..end].replace('\0', "\\0")) else {
                continue;
            };
            // SAFETY: both strings remain NUL-terminated and live for the
            // synchronous liblog call; no pointer is retained by Android.
            unsafe {
                __android_log_write(priority, c"Nova".as_ptr(), line.as_ptr());
            }
        }
    }

    /// Forward every panic to logcat (tag `Nova`, priority FATAL) before the
    /// previous hook runs. Writes straight to liblog rather than through
    /// `tracing`, so a panic inside the subscriber or a filtered level cannot
    /// hide it. `adb logcat -s Nova:F` then shows the thread, location and
    /// message that preceded a `Fatal signal 6 (SIGABRT)` tombstone.
    pub(super) fn install_panic_logcat() {
        const ANDROID_LOG_FATAL: c_int = 7;
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("<non-string payload>");
            let location = info
                .location()
                .map(ToString::to_string)
                .unwrap_or_else(|| "?".into());
            let message = format!(
                "panic in thread '{}' at {location} (pointer width {}): {payload}",
                thread.name().unwrap_or("<unnamed>"),
                usize::BITS,
            );
            write_lines(ANDROID_LOG_FATAL, &message);
            // For About's "Last time Nova closed", if this ends the process.
            crate::app::last_exit::note_panic(&message);
            previous(info);
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);
    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn rust_log_filters_sync_events_and_preserves_structured_fields() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = Buffer(bytes.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(filter("warn,nova_sync=debug"))
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: "nova_sync", trigger = "explicit", record_count = 3, "sync event");
            tracing::debug!(target: "unrelated", "hidden debug event");
            tracing::trace!(target: "nova_sync", "hidden trace event");
            tracing::warn!(target: "unrelated", "visible warning");
        });
        let output = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(output.contains("trigger=\"explicit\""));
        assert!(output.contains("record_count=3"));
        assert!(output.contains("visible warning"));
        assert!(!output.contains("hidden"));
    }
}
