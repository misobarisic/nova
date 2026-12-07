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
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

/// What giving the verified download to the system came to.
enum Handoff {
    /// The installer (or the restarting helper) has it.
    Started(&'static str),
    /// Waiting for the user to allow installs; polled until granted.
    NeedsPermission(&'static str),
    Failed(&'static str),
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

fn clear_dir(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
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
    let result = transport::download(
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
        std::io::copy(&mut file, &mut hasher).map_err(|_| cleanup("download"))?;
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
            self.set_phase(0, String::new());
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
                platform::open_permission_settings();
            }
            (3, 0) => self.handoff(),
            _ => self.close(),
        }
    }

    fn start(self: &Rc<Self>) {
        let (choice, dir, fallback_url) = {
            let state = self.state.borrow();
            let Some(release) = state.release.as_ref() else {
                return;
            };
            (
                platform::choose(release),
                platform::work_dir(release),
                release.url(),
            )
        };
        let (Some(choice), Some(dir)) = (choice, dir) else {
            // No file for this device, or no place to put it: the release page.
            if let Some(url) = fallback_url
                && let Err(error) = crate::player::open_browser(&url)
            {
                eprintln!("nova: could not open release: {error}");
            }
            self.set_phase(
                4,
                text::tr("Nova can't update itself here. The release page was opened.").into(),
            );
            return;
        };
        if assets::safe_file_name(&choice.name).is_none() {
            self.set_phase(4, text::tr("The update could not be downloaded.").into());
            return;
        }
        clear_dir(&dir);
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
            if platform::permission_granted() {
                self.handoff();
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
            Handoff::NeedsPermission(message) => {
                self.set_phase(2, message.into());
                // Keep polling: returning with the switch on resumes the install.
                if !self.install.timer.running() {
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
                }
            }
            Handoff::Started(message) => {
                self.install.timer.stop();
                self.set_phase(3, message.into());
            }
            Handoff::Failed(message) => {
                self.install.timer.stop();
                self.set_phase(4, message.into());
            }
        }
    }
}
