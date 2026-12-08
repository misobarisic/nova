//! Saved logs: a size-capped copy of the tracing output in the app data dir,
//! shown by Settings → Advanced → Logs. stderr (desktop) and logcat (Android)
//! stay the primary sinks; this file is an extra, best-effort one.
//!
//! Layout: `<app data dir>/logs/nova.log` plus one rotated `nova.log.1`, each
//! capped at [`FILE_CAP`] (about 4 MB in all). Rotation renames the full file
//! over the old `.1`.
//!
//! Writes never touch the disk per event: events append to an in-memory
//! buffer behind a mutex, which goes to the file once it grows past
//! [`FLUSH_BYTES`], on a warning or error, or from a background flusher every
//! [`FLUSH_INTERVAL`]. Nothing is fsynced. Any write failure (read-only dir,
//! full disk) disables the file for the rest of the session; the app keeps
//! running and keeps logging to stderr/logcat.
//!
//! `diagnostics::init` installs the layer before the data dir is known (on
//! Android `android_main` sets the files dir afterwards), so events before
//! [`start`] wait in a bounded buffer and land after the session header.
use std::borrow::Cow;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, Once};
use std::time::Duration;
use tracing::{Level, Metadata};
use tracing_subscriber::fmt::MakeWriter;

/// Size cap of each of the two files.
const FILE_CAP: u64 = 2 * 1024 * 1024;
/// Events kept in memory before [`start`] opens the file; later ones drop.
const PENDING_CAP: usize = 256 * 1024;
/// Buffered bytes that trigger a write without waiting for the flusher.
const FLUSH_BYTES: usize = 16 * 1024;
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);
const FILE_NAME: &str = "nova.log";
const ROTATED_NAME: &str = "nova.log.1";

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// Before [`start`]: buffer up to [`PENDING_CAP`].
    Pending,
    Open,
    /// Opening or writing failed; drop everything.
    Disabled,
}

struct Sink {
    state: State,
    buf: Vec<u8>,
    dir: Option<PathBuf>,
    file: Option<File>,
    /// Bytes already in the current `nova.log`.
    written: u64,
}

static SINK: Mutex<Sink> = Mutex::new(Sink {
    state: State::Pending,
    buf: Vec::new(),
    dir: None,
    file: None,
    written: 0,
});

fn sink() -> MutexGuard<'static, Sink> {
    // A panic while holding the lock must not take logging down with it.
    SINK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The log folder: `<app data dir>/logs`.
pub fn dir() -> PathBuf {
    nova_config::app_data_dir().join("logs")
}

/// The current log file.
pub fn path() -> PathBuf {
    dir().join(FILE_NAME)
}

/// Directives for the file layer: info and above by default (with the
/// chattiest networking dependencies held to warnings), then `RUST_LOG`, so
/// its targets and debug filters apply here as well. A bare level in
/// `RUST_LOG` replaces the `info` default.
pub(crate) fn directives(rust_log: Option<&str>) -> String {
    let base = "info,iroh=warn,iroh_relay=warn,iroh_quinn=warn,iroh_quinn_proto=warn,\
                quinn=warn,quinn_proto=warn,netwatch=warn,portmapper=warn,\
                swarm_discovery=warn,librqbit_dht=warn,hickory_proto=warn,\
                hickory_resolver=warn";
    match rust_log.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => format!("{base},{value}"),
        None => base.into(),
    }
}

/// Open the file for this session: write the session header, then the
/// events buffered since process start. Idempotent; called once the app
/// data dir is known (foreground start and Android's job-only start).
pub fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let dir = dir();
        {
            let mut sink = sink();
            let pending = std::mem::take(&mut sink.buf);
            sink.dir = Some(dir.clone());
            match open_current(&dir) {
                Ok((file, len)) => {
                    sink.file = Some(file);
                    sink.written = len;
                    sink.state = State::Open;
                    sink.buf.extend_from_slice(session_header().as_bytes());
                    sink.buf.extend_from_slice(&pending);
                    sink.flush_locked();
                }
                Err(error) => {
                    sink.state = State::Disabled;
                    // stderr only: a tracing event here would re-enter the sink.
                    eprintln!("nova: log file unavailable in {}: {error}", dir.display());
                    return;
                }
            }
        }
        // Quiet stretches still reach the file within a couple of seconds.
        let _ = std::thread::Builder::new()
            .name("nova-log-flush".into())
            .spawn(|| {
                loop {
                    std::thread::sleep(FLUSH_INTERVAL);
                    let mut sink = sink();
                    if sink.state == State::Disabled {
                        return;
                    }
                    sink.flush_locked();
                }
            });
    });
}

/// Write buffered events now (before reading the file back).
pub fn flush() {
    sink().flush_locked();
}

/// The last `max_lines` lines of the saved log, oldest first, reaching into
/// the rotated file when the current one is shorter. Blocking file I/O: call
/// from a worker.
pub fn tail(max_lines: usize) -> io::Result<String> {
    flush();
    let dir = dir();
    // Each file holds at most FILE_CAP bytes, so reading the tail of both
    // is bounded; 512 KiB per file covers 500 typical lines.
    let current = read_tail(&dir.join(FILE_NAME), 512 * 1024)?;
    let mut lines: Vec<&str> = current.lines().collect();
    let rotated;
    if lines.len() < max_lines {
        rotated = read_tail(&dir.join(ROTATED_NAME), 512 * 1024).unwrap_or_default();
        let mut older: Vec<&str> = rotated.lines().collect();
        older.append(&mut lines);
        lines = older;
    }
    let start = lines.len().saturating_sub(max_lines);
    Ok(lines[start..].join("\n"))
}

/// Delete both files and start an empty `nova.log`.
pub fn clear() -> io::Result<()> {
    let mut sink = sink();
    sink.buf.clear();
    sink.file = None;
    sink.written = 0;
    let dir = sink.dir.clone().unwrap_or_else(dir);
    if let Err(error) = fs::remove_file(dir.join(ROTATED_NAME))
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    fs::create_dir_all(&dir)?;
    let file = File::create(dir.join(FILE_NAME))?;
    if sink.state == State::Open {
        sink.file = Some(file);
    }
    Ok(())
}

/// The tracing writer for the file layer (see `diagnostics::init`).
pub(crate) struct LogFile;

pub(crate) struct Event {
    urgent: bool,
    bytes: Vec<u8>,
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = Event;
    fn make_writer(&'a self) -> Event {
        Event {
            urgent: false,
            bytes: Vec::new(),
        }
    }
    fn make_writer_for(&'a self, metadata: &Metadata<'_>) -> Event {
        Event {
            urgent: *metadata.level() <= Level::WARN,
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
        if self.bytes.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.bytes);
        let text = redact(&text);
        let mut sink = sink();
        match sink.state {
            State::Disabled => {}
            State::Pending => {
                if sink.buf.len() + text.len() <= PENDING_CAP {
                    sink.buf.extend_from_slice(text.as_bytes());
                }
            }
            State::Open => {
                sink.buf.extend_from_slice(text.as_bytes());
                // Warnings and errors go out at once: they are what a
                // shared log is for, and the process may be about to die.
                if self.urgent || sink.buf.len() >= FLUSH_BYTES {
                    sink.flush_locked();
                }
            }
        }
    }
}

impl Sink {
    fn flush_locked(&mut self) {
        if self.state != State::Open || self.buf.is_empty() {
            return;
        }
        if self.written > 0 && self.written + self.buf.len() as u64 > FILE_CAP {
            if let Err(error) = self.rotate() {
                self.disable(&error);
                return;
            }
        }
        if self.file.is_none() {
            // A failed `clear` left no file: reopen lazily.
            match self.dir.as_deref().map(open_current) {
                Some(Ok((file, len))) => {
                    self.file = Some(file);
                    self.written = len;
                }
                Some(Err(error)) => return self.disable(&error),
                None => return,
            }
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        match file.write_all(&self.buf) {
            Ok(()) => self.written += self.buf.len() as u64,
            Err(error) => return self.disable(&error),
        }
        self.buf.clear();
    }

    fn rotate(&mut self) -> io::Result<()> {
        let Some(dir) = self.dir.clone() else {
            return Ok(());
        };
        self.file = None;
        let rotated = dir.join(ROTATED_NAME);
        // Windows cannot rename over an existing file.
        let _ = fs::remove_file(&rotated);
        fs::rename(dir.join(FILE_NAME), &rotated)?;
        let (file, len) = open_current(&dir)?;
        self.file = Some(file);
        self.written = len;
        Ok(())
    }

    fn disable(&mut self, error: &io::Error) {
        self.state = State::Disabled;
        self.file = None;
        self.buf = Vec::new();
        eprintln!("nova: log file disabled: {error}");
    }
}

fn open_current(dir: &Path) -> io::Result<(File, u64)> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FILE_NAME))?;
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    Ok((file, len))
}

/// Up to the last `limit` bytes of `path`, starting at a line boundary.
fn read_tail(path: &Path, limit: u64) -> io::Result<String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    let skip = len.saturating_sub(limit);
    file.seek(SeekFrom::Start(skip))?;
    let mut bytes = Vec::with_capacity((len - skip) as usize);
    file.read_to_end(&mut bytes)?;
    if skip > 0 {
        // Drop the partial first line.
        let cut = bytes.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
        bytes.drain(..cut);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn session_header() -> String {
    format!(
        "==== Nova {} · {}/{} · {} ====\n",
        crate::version::DISPLAY,
        std::env::consts::OS,
        std::env::consts::ARCH,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z"),
    )
}

/// Strip what could carry credentials from URLs before they reach a file the
/// user may share: user info, query strings and fragments, and path segments
/// that look like addon configuration (Stremio addons keep API keys in the
/// path, e.g. `/realdebrid=KEY/manifest.json` or a long base64 blob). Also
/// masks `Bearer` tokens.
pub(crate) fn redact(text: &str) -> Cow<'_, str> {
    if !text.contains("://") && !text.contains("Bearer ") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = next_url(rest) {
        out.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(url.len());
        // Trailing punctuation belongs to the sentence, not the URL.
        let trimmed = url[..end].trim_end_matches(['.', ',', ';', ':', ')', ']', '}']);
        redact_url(trimmed, &mut out);
        rest = &url[trimmed.len()..];
    }
    out.push_str(rest);
    redact_bearer(&mut out);
    Cow::Owned(out)
}

/// Byte offset of the next `scheme://` in `text`, including the scheme.
fn next_url(text: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = text[from..].find("://") {
        let at = from + found;
        let scheme_start = text[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map_or(0, |i| i + 1);
        if scheme_start < at {
            return Some(scheme_start);
        }
        from = at + 3;
    }
    None
}

fn redact_url(url: &str, out: &mut String) {
    let Some(scheme_end) = url.find("://") else {
        out.push_str(url);
        return;
    };
    let (scheme, after) = url.split_at(scheme_end + 3);
    out.push_str(scheme);
    let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..authority_end];
    // `user:password@host` keeps only the host.
    out.push_str(
        authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host),
    );
    let rest = &after[authority_end..];
    let path_end = rest.find(['?', '#']).unwrap_or(rest.len());
    for (i, segment) in rest[..path_end].split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        if secret_segment(segment) {
            out.push_str("[redacted]");
        } else {
            out.push_str(segment);
        }
    }
    if path_end < rest.len() {
        out.push_str(if rest[path_end..].starts_with('?') {
            "?[redacted]"
        } else {
            "#[redacted]"
        });
    }
}

fn secret_segment(segment: &str) -> bool {
    segment.len() >= 24
        || segment.contains('=')
        || segment.contains('|')
        || segment.contains("%7B")
        || segment.contains("%7b")
        || segment.contains('{')
}

fn redact_bearer(text: &mut String) {
    let mut from = 0;
    while let Some(found) = text[from..].find("Bearer ") {
        let start = from + found + "Bearer ".len();
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ','))
            .map_or(text.len(), |i| start + i);
        text.replace_range(start..end, "[redacted]");
        from = start + "[redacted]".len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_addon_configuration_queries_and_user_info() {
        let line = "fetch failed for url (https://torrentio.strem.fun/realdebrid=ABC123/manifest.json): 500";
        assert_eq!(
            redact(line),
            "fetch failed for url (https://torrentio.strem.fun/[redacted]/manifest.json): 500"
        );
        assert_eq!(
            redact("GET https://user:pw@api.example.com/v1/items?api_key=SECRET#frag done"),
            "GET https://api.example.com/v1/items?[redacted] done"
        );
        assert_eq!(
            redact(
                "see https://addon.example/eyJhbGciOiJIUzI1NiJ9eyJhbGciOiJ/stream/movie/tt1234567.json."
            ),
            "see https://addon.example/[redacted]/stream/movie/tt1234567.json."
        );
    }

    #[test]
    fn leaves_plain_text_and_short_paths_alone() {
        let line = "sync finished: 3 records";
        assert!(matches!(redact(line), Cow::Borrowed(_)));
        assert_eq!(
            redact("open https://v3-cinemeta.strem.io/manifest.json"),
            "open https://v3-cinemeta.strem.io/manifest.json"
        );
    }

    #[test]
    fn masks_bearer_tokens() {
        assert_eq!(
            redact("header Authorization: Bearer abc.def.ghi, retry"),
            "header Authorization: Bearer [redacted], retry"
        );
    }

    #[test]
    fn file_directives_default_to_info_and_append_rust_log() {
        assert!(directives(None).starts_with("info,"));
        assert!(directives(Some("warn,nova_sync=debug")).ends_with(",warn,nova_sync=debug"));
        assert_eq!(directives(Some("  ")), directives(None));
    }

    #[test]
    fn read_tail_starts_at_a_line_boundary() {
        let dir = std::env::temp_dir().join(format!("nova-log-tail-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.log");
        fs::write(&file, "first line\nsecond line\nthird\n").unwrap();
        assert_eq!(read_tail(&file, 10).unwrap(), "third\n");
        assert_eq!(
            read_tail(&file, 1024).unwrap(),
            "first line\nsecond line\nthird\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
