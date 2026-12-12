//! Picture → Crop black bars. Black bars baked into the frame (a 2.39:1 film
//! inside 16:9, a 4:3 remaster with side bars) leave Fit, Fill and Stretch
//! nothing to do, because mpv sees a full 16:9 picture. Once per load this
//! runs ffmpeg's `cropdetect` for a few seconds of playback, then removes the
//! filter and crops with `video-crop`.
//!
//! `cropdetect` only reads system-memory frames, so a direct hardware decoder
//! switches to its `-copy` twin while it runs and is put back afterwards.

use libmpv2::Mpv;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const LABEL: &str = "nova-cropdetect";
const FILTER: &str = "@nova-cropdetect:lavfi=[cropdetect=limit=24:round=2:reset=0]";
/// Seconds of advancing playback the detector watches before deciding.
const WATCH_SECS: f64 = 3.0;
/// Wall-clock limit, so a paused or stalled stream never keeps the filter.
const DEADLINE: Duration = Duration::from_secs(40);
const POLL: Duration = Duration::from_millis(300);

/// Shared with the player: whether cropping is on, and a generation that a
/// new load or a toggle bumps to retire a running detection.
#[derive(Default)]
pub(crate) struct AutoCrop {
    pub enabled: AtomicBool,
    generation: AtomicU64,
}

impl AutoCrop {
    /// Retire any running detection and drop the current crop.
    pub(crate) fn reset(&self, mpv: &Mpv) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = mpv.command("vf", &["remove", &format!("@{LABEL}")]);
        let _ = mpv.set_property("video-crop", "");
    }
}

/// The crop to apply, or None when the bars are too thin to matter (under 2%
/// of the picture on both axes) or the detector reported nothing usable.
pub(crate) fn crop_for(width: i64, height: i64, crop: (i64, i64, i64, i64)) -> Option<String> {
    let (w, h, x, y) = crop;
    if width <= 0 || height <= 0 || w <= 0 || h <= 0 || x < 0 || y < 0 {
        return None;
    }
    if x + w > width || y + h > height {
        return None;
    }
    // A crop that keeps less than half the picture is a dark scene, not bars.
    if w * 2 < width || h * 2 < height {
        return None;
    }
    let thin = |kept: i64, full: i64| (full - kept) * 50 < full;
    if thin(w, width) && thin(h, height) {
        return None;
    }
    Some(format!("{w}x{h}+{x}+{y}"))
}

fn metadata(mpv: &Mpv, key: &str) -> Option<i64> {
    mpv.get_property::<String>(&format!(
        "vf-metadata/{LABEL}/by-key/lavfi.cropdetect.{key}"
    ))
    .ok()?
    .trim()
    .parse()
    .ok()
}

fn detected(mpv: &Mpv) -> Option<(i64, i64, i64, i64)> {
    Some((
        metadata(mpv, "w")?,
        metadata(mpv, "h")?,
        metadata(mpv, "x")?,
        metadata(mpv, "y")?,
    ))
}

/// The `-copy` twin of a direct hardware decoder, when it has one.
fn copy_mode(current: &str) -> Option<String> {
    match current {
        "" | "no" => None,
        value if value.ends_with("-copy") => None,
        value => Some(format!("{value}-copy")),
    }
}

/// Start one detection for the file that is loading now.
pub(crate) fn start(state: Arc<super::State>) {
    if !state.autocrop.enabled.load(Ordering::SeqCst) {
        return;
    }
    let generation = state.autocrop.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let live = move |crop: &AutoCrop| {
        crop.enabled.load(Ordering::SeqCst) && crop.generation.load(Ordering::SeqCst) == generation
    };
    let _ = std::thread::Builder::new()
        .name("nova-autocrop".into())
        .spawn(move || {
            let crop = &state.autocrop;
            let with = |f: &mut dyn FnMut(&Mpv)| {
                if let Ok(guard) = state.mpv.lock()
                    && let Some(mpv) = guard.as_ref()
                {
                    f(mpv);
                }
            };
            let started = Instant::now();
            // Wait for the first frames of the new file.
            let mut size = (0, 0);
            while live(crop) && started.elapsed() < DEADLINE {
                with(&mut |mpv| {
                    size = (
                        mpv.get_property::<i64>("video-params/w").unwrap_or(0),
                        mpv.get_property::<i64>("video-params/h").unwrap_or(0),
                    );
                });
                if size.0 > 0 && size.1 > 0 {
                    break;
                }
                std::thread::sleep(POLL);
            }
            if !live(crop) || size.0 <= 0 {
                return;
            }
            let mut restore_hwdec: Option<String> = None;
            let mut added = false;
            let mut watch_from = None;
            with(&mut |mpv| {
                let current = mpv
                    .get_property::<String>("hwdec-current")
                    .unwrap_or_default();
                if let Some(copy) = copy_mode(&current) {
                    restore_hwdec = mpv.get_property::<String>("hwdec").ok();
                    let _ = mpv.set_property("hwdec", copy.as_str());
                }
                added = mpv.command("vf", &["add", FILTER]).is_ok();
                watch_from = mpv.get_property::<f64>("playback-time").ok();
            });
            let mut result = None;
            if added {
                let mut last = None;
                let mut steady = 0;
                while live(crop) && started.elapsed() < DEADLINE {
                    std::thread::sleep(POLL);
                    let mut now = None;
                    let mut seen = None;
                    with(&mut |mpv| {
                        now = mpv.get_property::<f64>("playback-time").ok();
                        seen = detected(mpv);
                    });
                    if watch_from.is_none() {
                        watch_from = now;
                    }
                    if seen.is_some() && seen == last {
                        steady += 1;
                    } else {
                        steady = 0;
                    }
                    last = seen;
                    let watched = match (watch_from, now) {
                        (Some(from), Some(now)) => now - from,
                        _ => 0.0,
                    };
                    if watched >= WATCH_SECS && steady >= 3 {
                        result = last;
                        break;
                    }
                }
            }
            with(&mut |mpv| {
                if added {
                    let _ = mpv.command("vf", &["remove", &format!("@{LABEL}")]);
                }
                if let Some(hwdec) = &restore_hwdec {
                    let _ = mpv.set_property("hwdec", hwdec.as_str());
                }
                if live(crop)
                    && let Some(value) = result.and_then(|found| crop_for(size.0, size.1, found))
                    && let Err(error) = mpv.set_property("video-crop", value.as_str())
                {
                    eprintln!("nova-player: could not crop black bars ({value}): {error}");
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_and_pillarbox_bars_are_cropped() {
        // 2.39:1 inside 1920x1080.
        assert_eq!(
            crop_for(1920, 1080, (1920, 800, 0, 140)).as_deref(),
            Some("1920x800+0+140")
        );
        // 4:3 inside 16:9.
        assert_eq!(
            crop_for(1920, 1080, (1440, 1080, 240, 0)).as_deref(),
            Some("1440x1080+240+0")
        );
    }

    #[test]
    fn thin_or_implausible_crops_are_ignored() {
        assert_eq!(crop_for(1920, 1080, (1920, 1072, 0, 4)), None);
        assert_eq!(crop_for(1920, 1080, (640, 400, 0, 0)), None);
        assert_eq!(crop_for(1920, 1080, (1920, 900, 0, 400)), None);
        assert_eq!(crop_for(0, 1080, (1920, 800, 0, 140)), None);
    }

    #[test]
    fn direct_decoders_use_their_copy_twin() {
        assert_eq!(copy_mode("vaapi").as_deref(), Some("vaapi-copy"));
        assert_eq!(copy_mode("d3d11va-copy"), None);
        assert_eq!(copy_mode("no"), None);
        assert_eq!(copy_mode(""), None);
    }
}
