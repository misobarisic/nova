//! Evidence for an output drop, for the log.
//!
//! mpv counts an output drop when a frame's time has already passed before it
//! could be drawn. Three things make a frame that late, and each needs a
//! different fix: the UI thread drew late, mpv's core handed the frame over
//! late, or the audio clock that times the video jumped ahead. A phone cannot
//! be profiled from here, so this keeps the last second of each signal and
//! words one line when the counter moves, plus one a minute for comparison.
//!
//! Pure bookkeeping; `lib.rs` feeds it from the render notifier and the tick.

use std::time::Instant;

/// Ticks kept: the counter is read up to half a second after the drop.
const RECENT: usize = 5;
/// Ticks between comparison lines while nothing drops (a minute).
const QUIET_TICKS: u32 = 240;
/// A larger change is a seek, a pause or a new file, not a timing fault.
const BREAK_US: i64 = 1_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Window {
    frames: u32,
    /// Longest wait between mpv asking for a draw and the draw starting.
    draw_wait: i64,
    /// Longest single `mpv_render_context_render` call.
    render: i64,
    /// Least time left to a frame's deadline when it was drawn.
    lead: Option<i64>,
    /// Longest step between two frames' deadlines.
    gap: i64,
    /// Jumps of the audio clock against real time; ahead is positive.
    audio_back: i64,
    audio_ahead: i64,
}

impl Window {
    fn merge(&mut self, other: &Window) {
        self.frames += other.frames;
        self.draw_wait = self.draw_wait.max(other.draw_wait);
        self.render = self.render.max(other.render);
        self.lead = match (self.lead, other.lead) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.gap = self.gap.max(other.gap);
        self.audio_back = self.audio_back.min(other.audio_back);
        self.audio_ahead = self.audio_ahead.max(other.audio_ahead);
    }

    fn words(&self) -> String {
        let ms = |us: i64| us as f64 / 1_000.0;
        let lead = self
            .lead
            .map_or_else(|| "-".into(), |lead| format!("{:.1}", ms(lead)));
        format!(
            "frames={} draw_wait_max={:.1}ms lead_min={lead}ms gap_max={:.1}ms audio_step={:+.1}..{:+.1}ms mpv_render_max={:.1}ms",
            self.frames,
            ms(self.draw_wait),
            ms(self.gap),
            ms(self.audio_back),
            ms(self.audio_ahead),
            ms(self.render),
        )
    }
}

#[derive(Debug, Default)]
pub(crate) struct DropProbe {
    /// Newest first; `recent[0]` is still filling.
    recent: [Window; RECENT],
    /// Everything since the last line.
    since_line: Window,
    last_target: Option<i64>,
    last_audio: Option<(f64, Instant)>,
    drops: Option<i64>,
    quiet: u32,
}

impl DropProbe {
    /// A draw started `waited_us` after mpv asked for it.
    pub(crate) fn drawn(&mut self, waited_us: i64) {
        let window = &mut self.recent[0];
        window.draw_wait = window.draw_wait.max(waited_us);
    }

    /// mpv took `took_us` to render into the window.
    pub(crate) fn rendered(&mut self, took_us: i64) {
        let window = &mut self.recent[0];
        window.render = window.render.max(took_us);
    }

    /// A new frame due at `target_us` is drawn at `now_us` (mpv's clock).
    pub(crate) fn frame(&mut self, target_us: i64, now_us: i64) {
        let window = &mut self.recent[0];
        window.frames += 1;
        let lead = target_us.saturating_sub(now_us);
        if lead.abs() < BREAK_US {
            window.lead = Some(window.lead.map_or(lead, |least| least.min(lead)));
        }
        if let Some(last) = self.last_target {
            let gap = target_us.saturating_sub(last);
            if (0..BREAK_US).contains(&gap) {
                window.gap = window.gap.max(gap);
            }
        }
        self.last_target = Some(target_us);
    }

    /// The audio position mpv reported at `at`. Between two readings it should
    /// advance by exactly the time that passed, times the speed.
    pub(crate) fn audio(&mut self, pts: f64, at: Instant, speed: f64) {
        if let Some((last_pts, last_at)) = self.last_audio {
            if at == last_at {
                return; // the same reading again
            }
            let passed = at.saturating_duration_since(last_at).as_secs_f64();
            if passed > 0.0 && speed.is_finite() && speed > 0.0 {
                // In real time, so a faster speed does not scale the jump.
                let step = (((pts - last_pts) / speed - passed) * 1e6) as i64;
                if step.abs() < BREAK_US {
                    let window = &mut self.recent[0];
                    window.audio_back = window.audio_back.min(step);
                    window.audio_ahead = window.audio_ahead.max(step);
                }
            }
        }
        self.last_audio = Some((pts, at));
    }

    /// Once per player tick with mpv's drop counter. Returns a line to log.
    pub(crate) fn tick(&mut self, drops: Option<i64>, playing: bool) -> Option<String> {
        if !playing {
            // Pauses, seeks and loads break every chain measured here.
            *self = Self {
                drops: drops.or(self.drops),
                ..Self::default()
            };
            return None;
        }
        // The counter restarts with each file; only a rise is a drop.
        let new = match (self.drops, drops) {
            (Some(before), Some(now)) if now > before => now - before,
            _ => 0,
        };
        if drops.is_some() {
            self.drops = drops;
        }
        self.since_line.merge(&self.recent[0]);
        let line = if new > 0 {
            let mut recent = Window::default();
            for window in &self.recent {
                recent.merge(window);
            }
            Some(format!(
                "output drop: +{new} (total {}); last second: {}",
                self.drops.unwrap_or(0),
                recent.words()
            ))
        } else {
            self.quiet += 1;
            (self.quiet >= QUIET_TICKS)
                .then(|| format!("no output drop for a minute: {}", self.since_line.words()))
        };
        if line.is_some() {
            self.quiet = 0;
            self.since_line = Window::default();
        }
        self.recent.rotate_right(1);
        self.recent[0] = Window::default();
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const FILM: i64 = 41_708;

    fn playing(probe: &mut DropProbe, frames: i64, from: i64) {
        for frame in 0..frames {
            let target = from + frame * FILM;
            probe.drawn(4_000);
            probe.frame(target, target - 20_000);
        }
    }

    #[test]
    fn a_drop_reports_the_last_second_and_steady_playback_stays_quiet() {
        let mut probe = DropProbe::default();
        assert_eq!(probe.tick(Some(0), true), None);
        playing(&mut probe, 6, 1_000_000);
        assert_eq!(probe.tick(Some(0), true), None);
        // The UI thread was held, a frame went missing, and the counter is
        // only read two ticks later.
        probe.drawn(95_000);
        probe.frame(1_000_000 + 7 * FILM, 1_000_000 + 7 * FILM + 12_000);
        assert_eq!(probe.tick(Some(0), true), None);
        assert_eq!(probe.tick(Some(0), true), None);
        let line = probe.tick(Some(1), true).unwrap();
        assert!(line.starts_with("output drop: +1 (total 1)"), "{line}");
        assert!(line.contains("draw_wait_max=95.0ms"), "{line}");
        assert!(line.contains("lead_min=-12.0ms"), "{line}");
        assert!(line.contains("gap_max=83.4ms"), "{line}");
        // Old evidence ages out of the next report.
        for _ in 0..RECENT {
            assert_eq!(probe.tick(Some(1), true), None);
        }
        let line = probe.tick(Some(2), true).unwrap();
        assert!(
            line.contains("frames=0 draw_wait_max=0.0ms lead_min=-ms"),
            "{line}"
        );
    }

    #[test]
    fn audio_clock_jumps_are_measured_against_real_time() {
        let mut probe = DropProbe::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        probe.audio(10.0, at(0), 1.0);
        probe.audio(10.0, at(0), 1.0);
        probe.audio(10.2, at(200), 1.0);
        // 46 ms ahead, then 6 ms back.
        probe.audio(10.446, at(400), 1.0);
        probe.audio(10.64, at(600), 1.0);
        let line = probe.tick(Some(1), true);
        assert_eq!(line, None);
        let line = probe.tick(Some(2), true).unwrap();
        assert!(line.contains("audio_step=-6.0..+46.0ms"), "{line}");
        // Twice the speed moves the position twice as fast, without a jump.
        let mut probe = DropProbe::default();
        probe.audio(10.0, at(0), 2.0);
        probe.audio(10.4, at(200), 2.0);
        // A seek is not a jump either.
        probe.audio(500.0, at(400), 2.0);
        probe.tick(Some(0), true);
        let line = probe.tick(Some(1), true).unwrap();
        assert!(line.contains("audio_step=+0.0..+0.0ms"), "{line}");
    }

    #[test]
    fn pauses_and_new_files_start_over() {
        let mut probe = DropProbe::default();
        probe.tick(Some(3), true);
        playing(&mut probe, 6, 1_000_000);
        probe.drawn(200_000);
        // Paused: nothing measured so far says anything about what follows.
        assert_eq!(probe.tick(Some(3), false), None);
        assert_eq!(probe.recent, [Window::default(); RECENT]);
        // A new file counts from zero again.
        assert_eq!(probe.tick(Some(0), true), None);
        assert!(probe.tick(Some(1), true).unwrap().contains("+1 (total 1)"));
    }

    #[test]
    fn quiet_playback_leaves_one_comparison_line_a_minute() {
        let mut probe = DropProbe::default();
        let mut lines = Vec::new();
        for tick in 0..(2 * QUIET_TICKS) {
            playing(&mut probe, 1, 1_000_000 + i64::from(tick) * FILM);
            lines.extend(probe.tick(Some(0), true));
        }
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("no output drop for a minute: frames=240"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("gap_max=41.7ms"), "{}", lines[0]);
    }
}
