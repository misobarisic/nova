//! Android in-app update: dialog actions, APK download, handoff to the system
//! installer. The dialog phase (`update_dialog_phase`): 0 asks, 1 downloads,
//! 2 waits for "install unknown apps", 3 has handed over, 4 failed. Workers
//! only send messages; every UI touch is on the event loop (timer poll).
use super::apk::{self, Choice};
use super::*;
use jni::objects::{GlobalRef, JObject, JObjectArray, JString, JValue};
use nova_ui::backend_text as text;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const CLASS_NAME: &str = "dev.misob.nova.NovaUpdateInstaller";
static CLASS: OnceLock<GlobalRef> = OnceLock::new();
const NOTES_LIMIT: usize = 1200;

enum Msg {
    Progress(u64, u64),
    Done,
    Failed(&'static str),
}

struct Job {
    rx: std::sync::mpsc::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    name: String,
}

#[derive(Default)]
pub(super) struct State {
    job: RefCell<Option<Job>>,
    /// A verified APK in the cache, waiting for the installer.
    ready: RefCell<Option<String>>,
    phase: Cell<i32>,
    timer: slint::Timer,
}

fn java<R>(
    f: impl FnOnce(&mut jni::JNIEnv, &JObject, &jni::objects::JClass) -> jni::errors::Result<R>,
) -> Option<R> {
    android_bg::with_app_context(|env, raw| {
        let context = unsafe { JObject::from_raw(raw) };
        let class = android_bg::app_class(env, &context, CLASS_NAME, &CLASS)?;
        f(env, &context, &class)
    })
}

fn device_abis() -> Vec<String> {
    java(|env, _, class| {
        let array: JObjectArray = env
            .call_static_method(class, "abis", "()[Ljava/lang/String;", &[])?
            .l()?
            .into();
        let mut abis = Vec::new();
        for i in 0..env.get_array_length(&array)? {
            let item: JString = env.get_object_array_element(&array, i)?.into();
            abis.push(env.get_string(&item)?.into());
        }
        Ok(abis)
    })
    .unwrap_or_default()
}

fn can_install() -> bool {
    java(|env, context, class| {
        env.call_static_method(
            class,
            "canInstall",
            "(Landroid/content/Context;)Z",
            &[JValue::Object(context)],
        )?
        .z()
    })
    .unwrap_or(false)
}

fn open_install_settings() -> bool {
    java(|env, context, class| {
        env.call_static_method(
            class,
            "openInstallSettings",
            "(Landroid/content/Context;)Z",
            &[JValue::Object(context)],
        )?
        .z()
    })
    .unwrap_or(false)
}

fn start_installer(name: &str) -> bool {
    java(|env, context, class| {
        let name = env.new_string(name)?;
        env.call_static_method(
            class,
            "install",
            "(Landroid/content/Context;Ljava/lang/String;)Z",
            &[JValue::Object(context), JValue::Object(&name)],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// `cache/updates`, the one directory `NovaUpdateProvider` serves.
fn updates_dir() -> Option<PathBuf> {
    let base = java(|env, context, _| {
        let file = env
            .call_method(context, "getCacheDir", "()Ljava/io/File;", &[])?
            .l()?;
        let path: JString = env
            .call_method(&file, "getAbsolutePath", "()Ljava/lang/String;", &[])?
            .l()?
            .into();
        Ok(String::from(env.get_string(&path)?))
    })?;
    let dir = PathBuf::from(base).join("updates");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn clear_dir(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(entry.path());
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
        apk::MAX_APK_BYTES,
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
    std::fs::rename(&part, dir.join(&choice.name)).map_err(|_| cleanup("download"))
}

fn megabytes(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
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
                .map(|b| apk::plain_notes(b, NOTES_LIMIT))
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
                open_install_settings();
            }
            (3, 0) => self.handoff(),
            _ => self.close(),
        }
    }

    fn start(self: &Rc<Self>) {
        let (choice, fallback_url) = {
            let state = self.state.borrow();
            let Some(release) = state.release.as_ref() else {
                return;
            };
            (
                apk::choose_asset(&release.assets, &device_abis()),
                release.url(),
            )
        };
        let (Some(choice), Some(dir)) = (choice, updates_dir()) else {
            // No APK for this device in the release (or no cache): the page.
            if let Some(url) = fallback_url
                && let Err(error) = crate::player::open_browser(&url)
            {
                eprintln!("nova: could not open release: {error}");
            }
            self.close();
            return;
        };
        if apk::safe_file_name(&choice.name).is_none() {
            self.set_phase(4, text::tr("The update could not be downloaded.").into());
            return;
        }
        clear_dir(&dir);
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        *self.install.job.borrow_mut() = Some(Job {
            rx,
            cancel: cancel.clone(),
            name: choice.name.clone(),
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
            if can_install() {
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
                        finished = Some((other, job.name.clone()));
                        break;
                    }
                }
            }
        }
        match finished {
            Some((Msg::Done, name)) => {
                self.install.job.borrow_mut().take();
                *self.install.ready.borrow_mut() = Some(name);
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

    /// Verified file in hand: ask for the install permission if needed, then
    /// give it to the system installer, which shows its own confirmation.
    fn handoff(self: &Rc<Self>) {
        let Some(name) = self.install.ready.borrow().clone() else {
            self.close();
            return;
        };
        if !can_install() {
            self.set_phase(
                2,
                text::tr("Allow Nova to install apps in Android settings, then come back.").into(),
            );
            if !open_install_settings() {
                self.set_phase(4, text::tr("Could not open the Android settings.").into());
                self.install.timer.stop();
                return;
            }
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
            return;
        }
        self.install.timer.stop();
        if start_installer(&name) {
            self.set_phase(
                3,
                text::tr("Android's installer is ready. Confirm there to finish updating.").into(),
            );
        } else {
            self.set_phase(4, text::tr("Could not start Android's installer.").into());
        }
    }
}
