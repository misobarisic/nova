//! Android side of the in-app updater: the JNI calls into
//! `NovaUpdateInstaller` and the one directory `NovaUpdateProvider` serves.
use super::super::assets::{self, Choice};
use super::super::*;
use super::Handoff;
use jni::objects::{GlobalRef, JObject, JObjectArray, JString, JValue};
use nova_ui::backend_text as text;
use std::sync::OnceLock;

const CLASS_NAME: &str = "dev.misob.nova.NovaUpdateInstaller";
static CLASS: OnceLock<GlobalRef> = OnceLock::new();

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

/// APK matching the device's ABIs, else the universal one.
pub(super) fn choose(release: &Release) -> Option<Choice> {
    assets::choose_asset(&release.assets, &device_abis())
}

/// Where the download goes; the provider serves exactly this directory.
pub(super) fn work_dir(_release: &Release) -> Option<PathBuf> {
    updates_dir()
}

/// The cache directory must have room for the APK.
pub(super) fn preflight(choice: &Choice) -> Result<(), &'static str> {
    let dir = updates_dir().ok_or(text::tr("Nova can't update itself here."))?;
    super::preflight::check_dir(&dir, choice.size, 1)
        .map_err(|r| r.message(text::tr("Not enough free storage for the update.")))
}

/// Android 8+ gates installs per app ("install unknown apps").
pub(super) fn missing_permission() -> Option<&'static str> {
    (!can_install())
        .then(|| text::tr("Allow Nova to install apps in Android settings, then come back."))
}

pub(super) fn request_permission() -> bool {
    open_install_settings()
}

pub(super) fn stage_name(name: &str) -> String {
    name.to_string()
}

pub(super) fn clean(dir: &std::path::Path) {
    super::preflight::clear_dir(dir);
}

pub(super) fn available() -> bool {
    true
}

/// Startup: the installed (or older) APK of a finished update, downloads that
/// died with an earlier process, and anything else in `cache/updates`. A newer
/// APK stays for an hour in case its installer screen is still open while
/// this activity is recreated; after that it goes too.
pub(super) fn sweep() {
    use std::time::Duration;
    let Some(dir) = updates_dir() else {
        return;
    };
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let keep = if path.is_dir() {
            false
        } else if name.ends_with(".part") {
            !super::preflight::untouched_for(&path, Duration::from_secs(60))
        } else {
            assets::apk_newer_than(&name, crate::version::BASE)
                && !super::preflight::untouched_for(&path, Duration::from_secs(60 * 60))
        };
        if !keep {
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

/// Nothing to unpack: a verified APK is ready as downloaded.
pub(super) fn finish(_choice: &Choice, _dir: &std::path::Path) -> Result<(), &'static str> {
    Ok(())
}

pub(super) fn restart() {}

pub(super) fn handoff(choice: &Choice, _dir: &std::path::Path) -> Handoff {
    if !can_install() {
        request_permission();
        return Handoff::Failed(text::tr(
            "Allow Nova to install apps in Android settings, then come back.",
        ));
    }
    if start_installer(&choice.name) {
        Handoff::Started(text::tr(
            "Android's installer is ready. Confirm there to finish updating.",
        ))
    } else {
        Handoff::Failed(text::tr("Could not start Android's installer."))
    }
}
