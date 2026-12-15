//! Presentation times for video frames on Android.
//!
//! mpv times video to audio, and the audio clock it reads jitters by a few
//! milliseconds. A 23.976 fps stream on a 120 Hz panel slips one refresh every
//! seven or eight seconds; while it crosses that edge, the jitter would decide
//! frame by frame which refresh a picture lands on, which reads as a dropped
//! frame. Frames are therefore drawn slightly early and handed to the
//! compositor with a smoothed display time, so the slip is one clean step.
//!
//! Pure arithmetic in CLOCK_MONOTONIC nanoseconds; the EGL side is in `lib.rs`.

const MS: i64 = 1_000_000;

/// mpv targets outside this window around now are not live video deadlines
/// (seeks, stalls, redraws without a time).
const EARLIEST: i64 = -20 * MS;
const LATEST: i64 = 150 * MS;
/// A larger error is a real timing change (seek, speed, variable frame rate),
/// not clock jitter: follow it at once.
const RESYNC: i64 = 12 * MS;
/// Share of the remaining error corrected per frame. The correction must stay
/// below the per-frame drift at the slip (about 50 us for 23.976 fps at 120 Hz).
const SMOOTHING: i64 = 128;

/// How long before its display time mpv should hand over a frame, in seconds.
/// Long enough to hide a late UI-thread turn, short enough that high frame
/// rates do not fill the buffer queue.
pub(crate) fn headroom(fps: Option<f32>) -> f64 {
    match fps {
        Some(fps) if fps > 0.0 => (0.6 / f64::from(fps)).min(0.025),
        _ => 0.0,
    }
}

/// Largest speed change used to fit the display, well below what can be heard.
/// NTSC rates need 0.1% (23.976 to 24).
pub(crate) const MAX_CADENCE_CHANGE: f64 = 0.002;

/// Playback speed at which `fps` divides the refresh rate evenly, so no refresh
/// slips: a whole number of refreshes per frame, or an alternating half (3:2).
/// `None` when that would need more than `MAX_CADENCE_CHANGE`.
pub(crate) fn cadence_speed(fps: f64, refresh: f64) -> Option<f64> {
    if !(fps.is_finite() && refresh.is_finite() && fps > 0.0 && refresh > 0.0) {
        return None;
    }
    let half_refreshes = (2.0 * refresh / fps).round();
    if half_refreshes < 2.0 {
        return None;
    }
    let speed = 2.0 * refresh / (half_refreshes * fps);
    ((speed - 1.0).abs() <= MAX_CADENCE_CHANGE).then_some(speed)
}

/// Time left until a frame's deadline, in nanoseconds. `target` is
/// `mpv_render_frame_info.target_time` and `now_us` is `mpv_get_time_us()`.
///
/// render.h documents the target in that call's microseconds, but mpv's clock
/// went to nanoseconds in 0.36 and `vo_libmpv.c` has handed out the frame's
/// nanosecond time unconverted since. Read as microseconds it lies centuries
/// ahead, so no frame was ever scheduled. Take whichever reading is near now,
/// so a corrected libmpv keeps working.
pub(crate) fn lead_ns(target: i64, now_us: i64) -> i64 {
    let as_ns = target.saturating_sub(now_us.saturating_mul(1_000));
    let as_us = target.saturating_sub(now_us).saturating_mul(1_000);
    if as_ns.abs() <= as_us.abs() {
        as_ns
    } else {
        as_us
    }
}

#[derive(Debug, Default)]
pub(crate) struct FramePacer {
    last: Option<i64>,
}

impl FramePacer {
    pub(crate) fn reset(&mut self) {
        self.last = None;
    }

    /// Display time for a new frame mpv wants shown at `target`, or `None` to
    /// show it as soon as possible.
    pub(crate) fn frame(&mut self, target: i64, now: i64, interval: i64) -> Option<i64> {
        if interval <= 0 || !(EARLIEST..=LATEST).contains(&(target - now)) {
            self.last = None;
            return None;
        }
        let smoothed = self
            .last
            .and_then(|last| {
                // More than one interval: mpv skipped frames to catch up.
                let steps = (target - last + interval / 2).div_euclid(interval);
                if !(1..=4).contains(&steps) {
                    return None;
                }
                let predicted = last + steps * interval;
                let error = target - predicted;
                (error.abs() <= RESYNC).then_some(predicted + error / SMOOTHING)
            })
            .unwrap_or(target);
        self.last = Some(smoothed);
        Some(smoothed)
    }

    /// Display time for a repaint of the current frame: never ahead of it.
    pub(crate) fn repaint(&self, now: i64) -> Option<i64> {
        self.last.filter(|&last| last > now && last - now <= LATEST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILM: i64 = 41_708_333;
    const REFRESH: i64 = 8_333_333;

    /// Repeatable jitter in -2..=2 ms.
    fn jitter(seed: &mut u64) -> i64 {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        ((*seed >> 33) % 4_001) as i64 * 1_000 - 2 * MS
    }

    /// Frames that were not held for exactly five refreshes.
    fn uneven(presented: &[i64]) -> usize {
        let refresh: Vec<i64> = presented
            .iter()
            .map(|time| (time + REFRESH - 1).div_euclid(REFRESH))
            .collect();
        refresh.windows(2).filter(|w| w[1] - w[0] != 5).count()
    }

    #[test]
    fn film_on_a_120_hz_panel_slips_cleanly() {
        let mut pacer = FramePacer::default();
        let mut seed = 7;
        let start = 1_000 * MS;
        let mut raw = Vec::new();
        let mut paced = Vec::new();
        // Two minutes, after ten seconds to settle.
        for frame in 0..(130 * 24) {
            let target = start + frame * FILM + jitter(&mut seed);
            let shown = pacer.frame(target, target - 20 * MS, FILM).unwrap();
            assert!((shown - target).abs() < 8 * MS, "stays with the audio");
            if frame >= 240 {
                raw.push(target);
                paced.push(shown);
            }
        }
        let (raw, paced) = (uneven(&raw), uneven(&paced));
        // The unavoidable slip is about one refresh every eight seconds.
        assert!((12..=45).contains(&paced), "paced: {paced}");
        assert!(raw > paced * 8, "raw: {raw}, paced: {paced}");
    }

    #[test]
    fn skipped_frames_keep_the_rhythm_and_seeks_resync() {
        let mut pacer = FramePacer::default();
        let start = 1_000 * MS;
        assert_eq!(pacer.frame(start, start, FILM), Some(start));
        let skipped = start + 2 * FILM;
        assert_eq!(pacer.frame(skipped, skipped, FILM), Some(skipped));
        let moved = skipped + FILM + 15 * MS;
        assert_eq!(pacer.frame(moved, moved, FILM), Some(moved));
        let seek = moved + 5_000 * MS;
        assert_eq!(pacer.frame(seek, seek, FILM), Some(seek));
    }

    #[test]
    fn times_outside_live_playback_are_not_scheduled() {
        let mut pacer = FramePacer::default();
        let now = 1_000 * MS;
        assert_eq!(pacer.frame(0, now, FILM), None);
        assert_eq!(pacer.frame(now + 200 * MS, now, FILM), None);
        assert_eq!(pacer.frame(now, now, 0), None);
        assert_eq!(pacer.repaint(now), None);
    }

    #[test]
    fn a_repaint_never_overtakes_the_queued_frame() {
        let mut pacer = FramePacer::default();
        let now = 1_000 * MS;
        pacer.frame(now + 20 * MS, now, FILM);
        assert_eq!(pacer.repaint(now + 5 * MS), Some(now + 20 * MS));
        assert_eq!(pacer.repaint(now + 25 * MS), None);
        pacer.reset();
        assert_eq!(pacer.repaint(now), None);
    }

    #[test]
    fn cadence_speed_fits_the_display_or_leaves_playback_alone() {
        let near = |fps, refresh, expected: f64| {
            let speed = cadence_speed(fps, refresh).unwrap();
            assert!(
                (speed - expected).abs() < 1e-6,
                "{fps} at {refresh}: {speed}"
            );
        };
        let film = 24_000.0 / 1_001.0;
        for refresh in [24.0, 48.0, 60.0, 120.0] {
            near(film, refresh, 1.001);
        }
        near(30_000.0 / 1_001.0, 120.0, 1.001);
        near(60_000.0 / 1_001.0, 60.0, 1.001);
        // Already even, including TVs that run at the NTSC rate.
        near(24.0, 120.0, 1.0);
        near(film, film, 1.0);
        near(film, 60_000.0 / 1_001.0, 1.0);
        near(24.0, 60_000.0 / 1_001.0, 1.0 / 1.001);
        // Would need an audible change.
        assert_eq!(cadence_speed(25.0, 120.0), None);
        assert_eq!(cadence_speed(25.0, 60.0), None);
        assert_eq!(cadence_speed(film, 90.0), None);
        assert_eq!(cadence_speed(120.0, 60.0), None);
        assert_eq!(cadence_speed(0.0, 60.0), None);
        assert_eq!(cadence_speed(f64::NAN, 60.0), None);
    }

    #[test]
    fn film_fitted_to_the_panel_never_slips() {
        let mut pacer = FramePacer::default();
        let mut seed = 7;
        let interval = 5 * REFRESH;
        // Mid-refresh, where jitter alone must not move a frame.
        let start = 120 * REFRESH + REFRESH / 2;
        let shown: Vec<i64> = (0..(130 * 24))
            .map(|frame| {
                let target = start + frame * interval + jitter(&mut seed);
                pacer.frame(target, target - 20 * MS, interval).unwrap()
            })
            .skip(240)
            .collect();
        assert_eq!(uneven(&shown), 0);
    }

    #[test]
    fn frame_deadlines_are_read_in_the_unit_mpv_really_uses() {
        // An hour of uptime: mpv 0.41 reports nanoseconds beside a
        // microsecond clock.
        let now_us = 3_600_000_000;
        assert_eq!(lead_ns(now_us * 1_000 + 25 * MS, now_us), 25 * MS);
        assert_eq!(lead_ns(now_us * 1_000 - 3 * MS, now_us), -3 * MS);
        // The documented unit, should libmpv ever follow its header.
        assert_eq!(lead_ns(now_us + 25_000, now_us), 25 * MS);
        // Either way the pacer gets a live deadline.
        let mut pacer = FramePacer::default();
        let now = 1_000 * MS;
        let lead = lead_ns(now_us * 1_000 + 25 * MS, now_us);
        assert_eq!(pacer.frame(now + lead, now, FILM), Some(now + 25 * MS));
    }

    #[test]
    fn headroom_shrinks_with_the_frame_rate() {
        assert_eq!(headroom(None), 0.0);
        assert_eq!(headroom(Some(23.976)), 0.025);
        assert!((headroom(Some(60.0)) - 0.01).abs() < 1e-6);
    }
}
