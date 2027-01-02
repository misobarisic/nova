//! Reduce effects (Settings → Display) and the screen size backdrops decode at.
//!
//! Weak Android TV boxes stutter under the Cinema layer's full-screen scrims,
//! backdrop crossfades, focus scaling and row glides. The choice is
//! device-local because it describes the hardware: it lives under its own
//! storage key (like `screen_margins`), outside the synced settings object.
//! The effective value is published as `Effects.reduced`
//! (`crates/ui-shared/globals.slint`), which pages read to gate effects.
use super::*;

/// Storage key of the device-local choice: 0 Automatic, 1 On, 2 Off.
pub(super) const KEY: &str = "reduce_effects";

/// Storage key of the device-local video rendering choice (Settings → Player
/// internals): 0 Automatic, 1 High, 2 Light. Also describes the hardware.
pub(super) const VIDEO_KEY: &str = "video_rendering";

/// The stored choice; Automatic when nothing was saved.
pub(super) fn stored_index() -> i32 {
    read_json::<i32>(KEY).unwrap_or(0).clamp(0, 2)
}

pub(super) fn stored_video_index() -> i32 {
    read_json::<i32>(VIDEO_KEY).unwrap_or(0).clamp(0, 2)
}

/// Whether the player draws video the light way for a choice.
pub(super) fn light_video(index: i32) -> bool {
    match index {
        1 => false,
        2 => true,
        _ => low_end_device(),
    }
}

/// Whether effects are reduced for a choice. Automatic follows the hardware.
pub(super) fn reduced(index: i32) -> bool {
    match index {
        1 => true,
        2 => false,
        _ => low_end_device(),
    }
}

/// Publish the effective value for every page.
pub(super) fn apply(app: &nova_ui::AppWindow, index: i32) {
    app.global::<nova_ui::Effects>().set_reduced(reduced(index));
}

/// Full-screen hero art (Home showcase, TV hero) decoded at the screen's size
/// rather than the add-on's source size. The resolved size is part of the
/// cache key, so these are fetched once more after the cap first applies.
pub(super) fn screen_backdrop() -> ImageUse {
    ImageUse::Fixed(Some(nova_config::backdrop_screen_side()))
}

/// Tell the image policy how large the display is (once per process; the
/// display does not change under a running app on the devices that matter).
pub(super) fn init_screen_side() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(side) = display_longest_side() {
            nova_config::set_backdrop_screen_side(side);
        }
    });
}

/// Android: `ActivityManager.isLowRamDevice()` or under ~3 GB of RAM, the
/// class of TV box that stutters with the full effects. Queried once per
/// process. Desktop: never; reduced effects there are an explicit choice.
fn low_end_device() -> bool {
    #[cfg(target_os = "android")]
    {
        static LOW_END: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *LOW_END.get_or_init(|| {
            const LOW_RAM_KIB: u64 = 3 * 1024 * 1024;
            let small_ram = total_ram_kib().is_some_and(|kib| kib < LOW_RAM_KIB);
            small_ram || is_low_ram_device()
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// `MemTotal` from /proc/meminfo, readable by apps without JNI or permissions.
#[cfg(target_os = "android")]
fn total_ram_kib() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(target_os = "android")]
fn is_low_ram_device() -> bool {
    super::android_bg::with_app_context(|env, raw| {
        use jni::objects::{JObject, JValue};
        // SAFETY: `raw` is the Application Context global reference that
        // nova-android keeps alive for the whole call.
        let context = unsafe { JObject::from_raw(raw) };
        let detection = (|| {
            let name = env.new_string("activity")?;
            let service = env
                .call_method(
                    &context,
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            if service.is_null() {
                return Ok(false);
            }
            env.call_method(&service, "isLowRamDevice", "()Z", &[])?.z()
        })();
        // A failed service lookup must not poison subsequent JNI calls.
        if detection.is_err() {
            let _ = env.exception_clear();
        }
        detection
    })
    .unwrap_or(false)
}

/// Longest side of the display in physical pixels (Android:
/// `Resources.getDisplayMetrics()`). Desktop windows resize freely, so they
/// keep the 1920 default instead of following the window.
fn display_longest_side() -> Option<u32> {
    #[cfg(target_os = "android")]
    {
        super::android_bg::with_app_context(|env, raw| {
            use jni::objects::JObject;
            // SAFETY: `raw` is the Application Context global reference that
            // nova-android keeps alive for the whole call.
            let context = unsafe { JObject::from_raw(raw) };
            let detection = (|| {
                let resources = env
                    .call_method(
                        &context,
                        "getResources",
                        "()Landroid/content/res/Resources;",
                        &[],
                    )?
                    .l()?;
                let metrics = env
                    .call_method(
                        &resources,
                        "getDisplayMetrics",
                        "()Landroid/util/DisplayMetrics;",
                        &[],
                    )?
                    .l()?;
                let width = env.get_field(&metrics, "widthPixels", "I")?.i()?;
                let height = env.get_field(&metrics, "heightPixels", "I")?.i()?;
                Ok(width.max(height))
            })();
            if detection.is_err() {
                let _ = env.exception_clear();
            }
            detection
        })
        .filter(|side| *side > 0)
        .map(|side| side as u32)
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}
