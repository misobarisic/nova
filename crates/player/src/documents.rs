//! The user's own files on Android, which have an address (`content://…`) and
//! no path. mpv asks for every load of such an address here: the first one, a
//! seek that reopens, and the reloads for another decoder or a new renderer.
//!
//! Each load reads a descriptor of its own from its start, and mpv says when it
//! has finished with it, so nothing outside keeps or closes one. mpv treats the
//! contents as untrusted: they cannot point it at other files.
use libmpv2::{Mpv, mpv_error};
use libmpv2_sys::mpv_stream_cb_info;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SCHEME: &str = "content";
/// Another application opens the file and can hang, for example without a
/// network. The player gives up on a stream that shows nothing after 20 s.
const OPEN_LIMIT: Duration = Duration::from_secs(20);

/// Whether `url` is an address that the opener answers.
pub fn is_document(url: &str) -> bool {
    url.strip_prefix(SCHEME)
        .is_some_and(|rest| rest.starts_with("://"))
}

/// Why a document does not play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentError {
    NoPermission,
    NotFound,
    /// A pipe: the file is not on the device, as with cloud storage.
    NotSeekable,
    /// Text, such as a playlist, which could send the player elsewhere.
    NotVideo,
    Other,
}

impl DocumentError {
    /// What the user reads, in English.
    #[cfg_attr(test, allow(dead_code))]
    pub fn text(self) -> &'static str {
        match self {
            DocumentError::NoPermission => "Nova is not allowed to read this file.",
            DocumentError::NotFound => "This file is no longer there.",
            DocumentError::NotSeekable => {
                "This file can't be played from there. Copy it to this device first."
            }
            DocumentError::NotVideo => "This file is not a video.",
            DocumentError::Other => "This file could not be opened.",
        }
    }
}

type Opener = dyn Fn(&str) -> Result<OwnedFd, DocumentError> + Send + Sync;

/// Opens documents for every mpv core of the process.
struct Documents {
    opener: OnceLock<Box<Opener>>,
    /// Goes up when the load that asked is over.
    cancelled: AtomicU64,
    /// Why the last load that failed did.
    failure: Mutex<Option<(String, DocumentError)>>,
}

static DOCUMENTS: Documents = Documents::new();

/// How a document is opened. It runs on threads of its own, and gives a new
/// descriptor every time. Only the first call counts.
pub fn set_document_opener(
    opener: impl Fn(&str) -> Result<OwnedFd, DocumentError> + Send + Sync + 'static,
) {
    let _ = DOCUMENTS.opener.set(Box::new(opener));
}

/// Stop waiting for a document. mpv joins its loading thread before it starts
/// the next file, so call this before `stop` and `loadfile`.
pub(super) fn cancel() {
    DOCUMENTS.cancelled.fetch_add(1, Ordering::SeqCst);
}

/// Why the current load of `url` failed, once.
pub(super) fn take_failure(url: &str) -> Option<DocumentError> {
    DOCUMENTS
        .failure
        .lock()
        .unwrap()
        .take_if(|(failed, _)| failed == url)
        .map(|(_, error)| error)
}

/// A descriptor that a player can use, at its start.
pub fn checked_document(descriptor: OwnedFd) -> Result<File, DocumentError> {
    let mut file = File::from(descriptor);
    if file.metadata().is_ok_and(|metadata| metadata.is_dir()) {
        return Err(DocumentError::NotVideo);
    }
    let seek = |file: &mut File, to| {
        file.seek(to).map_err(|error| match error.kind() {
            ErrorKind::NotSeekable => DocumentError::NotSeekable,
            _ => DocumentError::Other,
        })
    };
    // A provider may offer a pipe as well as a file, and only the former
    // refuses this.
    seek(&mut file, SeekFrom::End(0))?;
    seek(&mut file, SeekFrom::Start(0))?;
    let mut head = Vec::new();
    file.by_ref()
        .take(256)
        .read_to_end(&mut head)
        .map_err(|_| DocumentError::Other)?;
    // No video format is all text, but every playlist is.
    if !head
        .iter()
        .any(|byte| *byte < b' ' && !b"\t\r\n".contains(byte))
    {
        return Err(DocumentError::NotVideo);
    }
    seek(&mut file, SeekFrom::Start(0))?;
    Ok(file)
}

impl Documents {
    const fn new() -> Self {
        Self {
            opener: OnceLock::new(),
            cancelled: AtomicU64::new(0),
            failure: Mutex::new(None),
        }
    }

    /// Open `url` for one load. `None` when that load is over.
    fn open(&'static self, url: &str, limit: Duration) -> Option<File> {
        *self.failure.lock().unwrap() = None;
        let load = self.cancelled.load(Ordering::SeqCst);
        let (sender, receiver) = channel();
        let address = url.to_owned();
        // An answer that comes too late is dropped with the channel, which
        // closes the descriptor.
        let started = std::thread::Builder::new()
            .name("nova-document".into())
            .spawn(move || {
                let opened = self
                    .opener
                    .get()
                    .ok_or(DocumentError::Other)
                    .and_then(|opener| opener(&address))
                    .and_then(checked_document);
                let _ = sender.send(opened);
            });
        let deadline = Instant::now() + limit;
        let opened = loop {
            if started.is_err() {
                break Err(DocumentError::Other);
            }
            match receiver.recv_timeout(Duration::from_millis(20)) {
                Ok(opened) => break opened,
                Err(RecvTimeoutError::Disconnected) => break Err(DocumentError::Other),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.cancelled.load(Ordering::SeqCst) != load {
                return None;
            }
            if Instant::now() > deadline {
                break Err(DocumentError::Other);
            }
        };
        match opened {
            Ok(file) => Some(file),
            Err(error) => {
                *self.failure.lock().unwrap() = Some((url.to_owned(), error));
                None
            }
        }
    }
}

/// Let `mpv` open documents.
pub(super) fn register(mpv: &Mpv) -> libmpv2::Result<()> {
    // SAFETY: the callbacks below keep to mpv's contract, and what they need
    // lives as long as the process.
    let status = unsafe {
        libmpv2_sys::mpv_stream_cb_add_ro(
            mpv.ctx.as_ptr().cast(),
            c"content".as_ptr(),
            std::ptr::null_mut(),
            Some(open),
        )
    };
    if status < 0 {
        Err(libmpv2::Error::Raw(status))
    } else {
        Ok(())
    }
}

// mpv calls these on its own threads, never two at once for one stream. None
// may panic or call mpv.

unsafe extern "C" fn open(
    _: *mut c_void,
    url: *mut c_char,
    info: *mut mpv_stream_cb_info,
) -> c_int {
    // SAFETY: mpv passes a terminated string.
    let url = unsafe { CStr::from_ptr(url) };
    let Some(file) = url
        .to_str()
        .ok()
        .and_then(|url| DOCUMENTS.open(url, OPEN_LIMIT))
    else {
        return mpv_error::LoadingFailed as c_int;
    };
    // SAFETY: mpv passes the structure to fill in, and `close` gets the file
    // back exactly once.
    unsafe {
        (*info).cookie = Box::into_raw(Box::new(file)).cast();
        (*info).read_fn = Some(read);
        (*info).seek_fn = Some(seek);
        (*info).size_fn = Some(size);
        (*info).close_fn = Some(close);
    }
    0
}

unsafe extern "C" fn read(file: *mut c_void, into: *mut c_char, length: u64) -> i64 {
    // SAFETY: the cookie of `open`, and mpv's writable buffer. mpv clears
    // nothing, but only what is written is ever read.
    let (file, into) = unsafe {
        (
            &mut *file.cast::<File>(),
            std::slice::from_raw_parts_mut(into.cast::<u8>(), length as usize),
        )
    };
    loop {
        match file.read(into) {
            Ok(count) => return count as i64,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return -1,
        }
    }
}

unsafe extern "C" fn seek(file: *mut c_void, to: i64) -> i64 {
    // SAFETY: the cookie of `open`.
    let file = unsafe { &mut *file.cast::<File>() };
    u64::try_from(to)
        .ok()
        .and_then(|to| file.seek(SeekFrom::Start(to)).ok())
        .map_or(mpv_error::Generic as i64, |at| at as i64)
}

unsafe extern "C" fn size(file: *mut c_void) -> i64 {
    // SAFETY: the cookie of `open`.
    let file = unsafe { &mut *file.cast::<File>() };
    // Not from its metadata, which is empty for a file that another
    // application serves.
    let size = file.stream_position().and_then(|at| {
        let size = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(at))?;
        Ok(size)
    });
    size.map_or(mpv_error::Unsupported as i64, |size| size as i64)
}

unsafe extern "C" fn close(file: *mut c_void) {
    // SAFETY: the cookie of `open`, which mpv gives up here.
    drop(unsafe { Box::from_raw(file.cast::<File>()) });
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// What the opener of these tests was asked for, and gave.
    static OPENED: Mutex<Vec<(String, i32)>> = Mutex::new(Vec::new());
    /// `content://test/slow` waits for this.
    static SLOW: Mutex<()> = Mutex::new(());

    fn folder() -> PathBuf {
        std::env::temp_dir().join(format!("nova-documents-{}", std::process::id()))
    }

    fn opener(url: &str) -> Result<OwnedFd, DocumentError> {
        let name = url.strip_prefix("content://test/").unwrap();
        let descriptor: OwnedFd = match name {
            "forbidden" => return Err(DocumentError::NoPermission),
            "pipe" => std::io::pipe().unwrap().0.into(),
            "slow" => {
                drop(SLOW.lock());
                File::open(folder().join("a%20š.wav")).unwrap().into()
            }
            name => File::open(folder().join(name))
                .map_err(|_| DocumentError::NotFound)?
                .into(),
        };
        OPENED
            .lock()
            .unwrap()
            .push((name.into(), descriptor.as_raw_fd()));
        Ok(descriptor)
    }

    /// Whether this process has a descriptor open on a test file.
    fn open_descriptors(of: &Path) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .filter(|target| target == of)
            .count()
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wav(seconds: usize) -> Vec<u8> {
        let samples = vec![0u8; seconds * 8000 * 2];
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(8000u32.to_le_bytes());
        wav.extend(16000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        wav
    }

    /// One test, because the opener and the cancellation are the process's.
    #[test]
    fn every_load_opens_the_document_anew_and_closes_it() {
        const URL: &str = "content://test/a%20š.wav";
        std::fs::create_dir_all(folder()).unwrap();
        let folder = folder().canonicalize().unwrap();
        let file = folder.join("a%20š.wav");
        std::fs::write(&file, wav(600)).unwrap();
        std::fs::write(
            folder.join("list"),
            format!("#EXTM3U\nfile://{}\n", file.display()),
        )
        .unwrap();
        set_document_opener(opener);
        let mpv = Mpv::with_initializer(|init| {
            init.set_property("config", false)?;
            init.set_property("vo", "null")?;
            init.set_property("ao", "null")
        })
        .unwrap();
        register(&mpv).unwrap();
        mpv.set_property("pause", true).unwrap();
        let at = |mpv: &Mpv| mpv.get_property::<f64>("time-pos").unwrap_or(-1.0);

        // The address stays the name of what plays, whatever it contains.
        crate::mpv_load::load_file_at(&mpv, URL, 200.0).unwrap();
        wait("the first load", || (at(&mpv) - 200.0).abs() < 0.1);
        assert_eq!(mpv.get_property::<String>("path").unwrap(), URL);
        assert_eq!(open_descriptors(&file), 1);
        // Far enough to leave what is cached, in both directions.
        for to in ["500", "5", "599"] {
            mpv.command("seek", &[to, "absolute"]).unwrap();
            let to: f64 = to.parse().unwrap();
            wait("a seek", || (at(&mpv) - to).abs() < 0.2);
        }
        assert_eq!(OPENED.lock().unwrap().len(), 1, "a seek opens nothing");

        // A reload, as for another decoder: from its start, and only once open.
        cancel();
        crate::mpv_load::load_file_at(&mpv, URL, 100.0).unwrap();
        wait("the reload", || (at(&mpv) - 100.0).abs() < 0.1);
        assert_eq!(OPENED.lock().unwrap().len(), 2);
        wait("the old one closes", || open_descriptors(&file) == 1);
        mpv.command("stop", &[]).unwrap();
        wait("stopping closes it", || open_descriptors(&file) == 0);

        // What does not play says why, once and only for itself.
        for (name, error) in [
            ("forbidden", DocumentError::NoPermission),
            ("gone", DocumentError::NotFound),
            ("pipe", DocumentError::NotSeekable),
            ("list", DocumentError::NotVideo),
            ("", DocumentError::NotVideo),
        ] {
            let url = format!("content://test/{name}");
            mpv.command("loadfile", &[&url]).unwrap();
            let mut failure = None;
            wait(name, || {
                failure = take_failure(&url);
                failure.is_some()
            });
            assert_eq!(failure, Some(error), "{name}");
            assert_eq!(take_failure(&url), None);
        }
        wait("nothing plays", || {
            mpv.get_property::<bool>("idle-active").unwrap_or(false)
        });

        // A provider that hangs does not hold the player, and its late answer
        // is closed.
        let hanging = SLOW.lock().unwrap();
        mpv.command("loadfile", &["content://test/slow"]).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        cancel();
        crate::mpv_load::load_file_at(&mpv, URL, 1.0).unwrap();
        wait("the next file", || (at(&mpv) - 1.0).abs() < 0.1);
        assert_eq!(take_failure("content://test/slow"), None);
        let before = OPENED.lock().unwrap().len();
        drop(hanging);
        wait("the late answer", || OPENED.lock().unwrap().len() > before);
        wait("it is closed", || open_descriptors(&file) == 1);
        drop(mpv);
        wait("the player is gone", || open_descriptors(&file) == 0);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_hanging_provider_is_given_up() {
        static LOCAL: Documents = Documents::new();
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let waiting = gate.clone();
        let _ = LOCAL.opener.set(Box::new(move |_| {
            drop(waiting.lock());
            Err(DocumentError::NotFound)
        }));
        assert!(
            LOCAL
                .open("content://a/1", Duration::from_millis(50))
                .is_none()
        );
        assert_eq!(
            LOCAL.failure.lock().unwrap().take(),
            Some(("content://a/1".into(), DocumentError::Other))
        );
        drop(held);
    }

    #[test]
    fn only_a_whole_scheme_is_a_document() {
        assert!(is_document("content://a/1"));
        for other in [
            "contents://a",
            "content:/a",
            "https://content://",
            "/content",
        ] {
            assert!(!is_document(other), "{other}");
        }
    }
}
