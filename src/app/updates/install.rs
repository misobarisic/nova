//! In-app update flow shared by Android and Windows: dialog actions, download,
//! verification, handoff. The dialog phase (`update_dialog_phase`): 0 asks,
//! 1 downloads, 2 waits for a permission the platform needs (Android's "install
//! unknown apps"), 3 has handed over, 4 failed. Workers only send messages;
//! every UI touch is on the event loop (timer poll). Platform parts:
//! `android.rs` (JNI, system installer) and `windows.rs` (zip, helper swap).
use super::assets::{self, Choice};
use super::*;
use nova_ui::backend_text as text;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as platform;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod linux;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
use linux as platform;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub(crate) use linux::wait_for_previous_instance;
mod preflight;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

/// What giving the verified download to the system came to.
// Each platform builds only some of these: the AppImage restarts, Android and Windows start or fail.
#[allow(dead_code)]
enum Handoff {
    /// The installer (or the restarting helper) has it.
    Started(&'static str),
    /// The new version is in place; offer a restart (AppImage).
    Restart(&'static str),
    Failed(&'static str),
}

/// Startup: remove files an earlier update left behind (Windows does this in
/// `crate::self_update::cleanup`).
#[cfg(any(target_os = "android", target_os = "linux"))]
pub(super) fn sweep() {
    platform::sweep();
}

/// Can this install update itself (Linux: only as an AppImage)?
pub(super) fn available() -> bool {
    platform::available()
}

const NOTES_LIMIT: usize = 1200;

enum Msg {
    Progress(u64, u64),
    Done,
    Failed(&'static str),
}

struct Job {
    rx: std::sync::mpsc::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    choice: Choice,
    dir: PathBuf,
}

#[derive(Default)]
pub(super) struct State {
    job: RefCell<Option<Job>>,
    /// The verified download and its directory, waiting for the handoff.
    ready: RefCell<Option<(Choice, PathBuf)>>,
    phase: Cell<i32>,
    timer: slint::Timer,
}

/// Worker: download, then check size and (when published) SHA-256.
fn download_and_verify(
    choice: &Choice,
    dir: &std::path::Path,
    cancel: &AtomicBool,
    tx: &std::sync::mpsc::Sender<Msg>,
) -> Result<(), &'static str> {
    let part = dir.join(format!("{}.part", choice.name));
    let mut last = std::time::Instant::now();
    let result = nova_media::net::updates::download(
        &choice.url,
        &part,
        assets::MAX_APK_BYTES,
        crate::version::BASE,
        cancel,
        |done, total| {
            if last.elapsed() >= Duration::from_millis(150) {
                last = std::time::Instant::now();
                let _ = tx.send(Msg::Progress(done, total.max(choice.size)));
            }
        },
    );
    let cleanup = |error| {
        let _ = std::fs::remove_file(&part);
        error
    };
    let size = result.map_err(|e| {
        eprintln!("nova: update download failed: {}", e.message);
        cleanup(if cancel.load(Ordering::Relaxed) {
            "cancelled"
        } else {
            "download"
        })
    })?;
    if size != choice.size {
        return Err(cleanup("verify"));
    }
    if let Some(expected) = &choice.sha256 {
        let mut file = std::fs::File::open(&part).map_err(|_| cleanup("download"))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match std::io::Read::read(&mut file, &mut buffer) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buffer[..n]),
                Err(_) => return Err(cleanup("download")),
            }
        }
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if &actual != expected {
            return Err(cleanup("verify"));
        }
    }
    std::fs::rename(&part, dir.join(&choice.name)).map_err(|_| cleanup("download"))?;
    platform::finish(choice, dir)
}

impl Controller {
    fn set_phase(&self, phase: i32, message: String) {
        self.install.phase.set(phase);
        if let Some(app) = self.app.upgrade() {
            app.set_update_dialog_phase(phase);
            app.set_update_dialog_message(message.into());
        }
    }

    pub(super) fn open_dialog(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        // A running download or a pending handoff keeps its state.
        if self.install.phase.get() == 0 {
            let notes = self
                .state
                .borrow()
                .release
                .as_ref()
                .and_then(|r| r.body.as_deref())
                .map(|b| assets::plain_notes(b, NOTES_LIMIT))
                .unwrap_or_default();
            app.set_update_dialog_notes(notes.into());
            app.set_update_progress(0.0);
            // Look before offering: no file for this device, a folder that
            // can't be written or too little space means no Update button.
            match self.blocked() {
                Some(reason) => self.set_phase(5, reason.into()),
                None => self.set_phase(0, String::new()),
            }
        }
        app.set_update_notice_visible(false);
        app.set_update_dialog_visible(true);
    }

    fn close(&self) {
        if let Some(job) = self.install.job.borrow_mut().take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.install.timer.stop();
        self.install.ready.borrow_mut().take();
        self.set_phase(0, String::new());
        if let Some(app) = self.app.upgrade() {
            app.set_update_dialog_visible(false);
        }
    }

    pub(super) fn dialog_action(self: &Rc<Self>, index: i32) {
        match (self.install.phase.get(), index) {
            (0, 0) | (4, 0) => self.start(),
            (0, 2) => {
                let mut state = self.state.borrow_mut();
                state.skipped = state.release.as_ref().map(|r| r.tag_name.clone());
                drop(state);
                self.save();
                self.close();
            }
            (2, 0) => {
                platform::request_permission();
            }
            (3, 0) => self.handoff(),
            (5, 0) => {
                self.open_release_page();
                self.close();
            }
            (6, 0) => {
                platform::restart();
                self.close();
            }
            _ => self.close(),
        }
    }

    /// Why this device can't take the update itself, if it can't.
    fn blocked(&self) -> Option<&'static str> {
        let state = self.state.borrow();
        let release = state.release.as_ref()?;
        let Some(choice) = platform::choose(release) else {
            return Some(text::tr(
                "This release has no file for Nova's in-app updater.",
            ));
        };
        platform::preflight(&choice).err()
    }

    fn open_release_page(&self) {
        let url = self.state.borrow().release.as_ref().and_then(Release::url);
        if let Some(url) = url
            && let Err(error) = crate::player::open_browser(&url)
        {
            eprintln!("nova: could not open release: {error}");
        }
    }

    fn start(self: &Rc<Self>) {
        if let Some(reason) = self.blocked() {
            self.set_phase(5, reason.into());
            return;
        }
        if let Some(message) = platform::missing_permission() {
            // Explain, send the user to the settings page, continue on return.
            platform::request_permission();
            self.set_phase(2, message.into());
            let weak = Rc::downgrade(self);
            self.install.timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(500),
                move || {
                    if let Some(controller) = weak.upgrade() {
                        controller.poll();
                    }
                },
            );
            return;
        }
        let (choice, dir) = {
            let state = self.state.borrow();
            let Some(release) = state.release.as_ref() else {
                return;
            };
            (platform::choose(release), platform::work_dir(release))
        };
        let (Some(mut choice), Some(dir)) = (choice, dir) else {
            self.set_phase(5, text::tr("Nova can't update itself here.").into());
            return;
        };
        if assets::safe_file_name(&choice.name).is_none() {
            self.set_phase(4, text::tr("The update could not be downloaded.").into());
            return;
        }
        // Where the download lands may differ from the release's name.
        choice.name = platform::stage_name(&choice.name);
        platform::clean(&dir);
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        *self.install.job.borrow_mut() = Some(Job {
            rx,
            cancel: cancel.clone(),
            choice: choice.clone(),
            dir: dir.clone(),
        });
        if let Some(app) = self.app.upgrade() {
            app.set_update_progress(0.0);
        }
        self.set_phase(1, text::update_download_progress(0, choice.size));
        std::thread::spawn(move || {
            let msg = match download_and_verify(&choice, &dir, &cancel, &tx) {
                Ok(()) => Msg::Done,
                Err(kind) => Msg::Failed(kind),
            };
            let _ = tx.send(msg);
        });
        let weak = Rc::downgrade(self);
        self.install.timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(200),
            move || {
                if let Some(controller) = weak.upgrade() {
                    controller.poll();
                }
            },
        );
    }

    fn poll(self: &Rc<Self>) {
        if self.install.phase.get() == 2 {
            // Back from the "install unknown apps" screen with the switch on.
            if platform::missing_permission().is_none() {
                self.install.timer.stop();
                if self.install.ready.borrow().is_some() {
                    self.handoff();
                } else {
                    self.start();
                }
            }
            return;
        }
        let mut finished = None;
        {
            let job = self.install.job.borrow();
            let Some(job) = job.as_ref() else {
                self.install.timer.stop();
                return;
            };
            while let Ok(msg) = job.rx.try_recv() {
                match msg {
                    Msg::Progress(done, total) => {
                        if let Some(app) = self.app.upgrade() {
                            app.set_update_progress(if total > 0 {
                                done as f32 / total as f32
                            } else {
                                0.0
                            });
                            app.set_update_dialog_message(
                                text::update_download_progress(done, total).into(),
                            );
                        }
                    }
                    other => {
                        finished = Some((other, (job.choice.clone(), job.dir.clone())));
                        break;
                    }
                }
            }
        }
        match finished {
            Some((Msg::Done, ready)) => {
                self.install.job.borrow_mut().take();
                *self.install.ready.borrow_mut() = Some(ready);
                self.handoff();
            }
            Some((Msg::Failed(kind), _)) => {
                self.install.job.borrow_mut().take();
                self.install.timer.stop();
                if kind != "cancelled" {
                    self.set_phase(
                        4,
                        text::tr(if kind == "verify" {
                            "The download did not match the release. Try again."
                        } else {
                            "The update could not be downloaded. Check your connection and try again."
                        })
                        .into(),
                    );
                }
            }
            _ => {}
        }
    }

    /// Verified download in hand: let the platform take it (Android asks for
    /// the install permission first and shows its own confirmation; Windows
    /// restarts into the helper that swaps the files).
    fn handoff(self: &Rc<Self>) {
        let Some((choice, dir)) = self.install.ready.borrow().clone() else {
            self.close();
            return;
        };
        match platform::handoff(&choice, &dir) {
            Handoff::Started(message) => {
                self.install.timer.stop();
                self.set_phase(3, message.into());
            }
            Handoff::Restart(message) => {
                self.install.timer.stop();
                self.set_phase(6, message.into());
            }
            Handoff::Failed(message) => {
                self.install.timer.stop();
                self.set_phase(4, message.into());
            }
        }
    }
}
