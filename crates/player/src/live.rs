//! What mpv is playing right now, read off the UI thread.
//!
//! A property read waits until mpv's core thread answers, and that thread also
//! feeds the decoder: in a busy moment every read can cost a frame's time. The
//! UI thread draws the video, so its 250 ms tick must not queue dozens of those
//! waits; the frame that falls due meanwhile is shown late and counts as an
//! output drop. A worker with its own mpv client takes one snapshot every
//! [`PERIOD`] instead, and the UI reads the latest.
//!
//! A change made from the UI (pause, seek, load, volume) calls [`Live::touch`]:
//! older snapshots stop counting at once, and callers read mpv directly until
//! the worker has caught up, so the controls never flick back to an old state.

use libmpv2::Mpv;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_millis(200);
/// The worker sleeps once nobody asked for a snapshot this long.
const IDLE_AFTER: Duration = Duration::from_secs(2);
/// Longest time a playing position is carried forward from its snapshot.
const MAX_CARRY: f64 = 0.4;

/// One reading of everything the player tick mirrors. `None` (or the neutral
/// value) while mpv has nothing to report.
#[derive(Clone, Debug)]
pub(crate) struct Values {
    read_at: Instant,
    /// Empty when no file is loaded, or the file changed during the reading.
    pub path: String,
    time_pos: Option<f64>,
    pub pause: Option<bool>,
    pub duration: Option<f64>,
    pub seekable: bool,
    pub cache_time: Option<f64>,
    pub cache_duration: Option<f64>,
    pub paused_for_cache: Option<bool>,
    pub via_network: Option<bool>,
    pub idle: Option<bool>,
    pub eof: bool,
    pub volume: f64,
    pub mute: bool,
    /// Selected audio and subtitle track ids (`None`: off or nothing loaded).
    pub aid: Option<i64>,
    pub sid: Option<i64>,
    pub speed: Option<f64>,
    /// mpv's `track-list` as JSON.
    pub tracks: Option<String>,
    /// Canvas height and its top and bottom margins, for subtitle placement.
    pub canvas: [f64; 3],
    #[cfg(any(target_os = "android", target_os = "windows", target_os = "linux"))]
    pub hwdec: String,
    #[cfg(target_os = "android")]
    pub container_fps: f64,
    /// Display size of the moving picture (no cover art), for Picture in
    /// Picture.
    #[cfg(target_os = "android")]
    pub picture: Option<(i32, i32)>,
    /// mpv's output drop counter, for the drop probe.
    #[cfg(target_os = "android")]
    pub drops: Option<i64>,
    /// The audio position mpv times video by, and when it was read.
    #[cfg(target_os = "android")]
    pub audio_clock: Option<(f64, Instant)>,
}

impl Values {
    pub(crate) fn read(mpv: &Mpv) -> Self {
        let path = mpv.get_property::<String>("path").unwrap_or_default();
        let mut values = Self {
            time_pos: mpv.get_property("time-pos").ok(),
            read_at: Instant::now(),
            pause: mpv.get_property("pause").ok(),
            duration: mpv.get_property("duration").ok(),
            seekable: mpv.get_property("seekable").unwrap_or(false),
            cache_time: mpv.get_property("demuxer-cache-time").ok(),
            cache_duration: mpv.get_property("demuxer-cache-duration").ok(),
            paused_for_cache: mpv.get_property("paused-for-cache").ok(),
            via_network: mpv.get_property("demuxer-via-network").ok(),
            idle: mpv.get_property("idle-active").ok(),
            eof: mpv.get_property("eof-reached").unwrap_or(false),
            volume: mpv.get_property("volume").unwrap_or(100.0),
            mute: mpv.get_property("mute").unwrap_or(false),
            aid: mpv.get_property("aid").ok(),
            sid: mpv.get_property("sid").ok(),
            speed: mpv.get_property("speed").ok(),
            tracks: mpv.get_property("track-list").ok(),
            canvas: canvas(mpv),
            #[cfg(any(target_os = "android", target_os = "windows", target_os = "linux"))]
            hwdec: mpv.get_property("hwdec-current").unwrap_or_default(),
            #[cfg(target_os = "android")]
            container_fps: mpv.get_property("container-fps").unwrap_or(0.0),
            #[cfg(target_os = "android")]
            picture: super::android_pip::picture_size(mpv),
            #[cfg(target_os = "android")]
            drops: mpv.get_property("frame-drop-count").ok(),
            // Stamped at once: the probe compares it with the time that passed.
            #[cfg(target_os = "android")]
            audio_clock: mpv
                .get_property::<f64>("audio-pts")
                .ok()
                .map(|pts| (pts, Instant::now())),
            path,
        };
        // A file that changed meanwhile would mix two files' facts.
        if mpv.get_property::<String>("path").unwrap_or_default() != values.path {
            values.path.clear();
        }
        values
    }

    /// The playhead now: a playing file moves on after its snapshot.
    pub(crate) fn position(&self) -> Option<f64> {
        self.position_after(self.read_at.elapsed())
    }

    fn position_after(&self, elapsed: Duration) -> Option<f64> {
        let position = self.time_pos?;
        if self.pause != Some(false) || self.eof || self.paused_for_cache == Some(true) {
            return Some(position);
        }
        let carried = position + elapsed.as_secs_f64().min(MAX_CARRY) * self.speed.unwrap_or(1.0);
        Some(match self.duration {
            Some(duration) if duration > position => carried.min(duration),
            _ => carried,
        })
    }
}

pub(crate) fn canvas(mpv: &Mpv) -> [f64; 3] {
    ["osd-dimensions/h", "osd-dimensions/mt", "osd-dimensions/mb"]
        .map(|name| mpv.get_property(name).unwrap_or(0.0))
}

struct Slot {
    values: Option<Arc<Values>>,
    /// Bumped by every change the UI makes; a snapshot begun before it is void.
    epoch: u64,
    wanted_until: Option<Instant>,
    stop: bool,
}

struct Shared {
    slot: Mutex<Slot>,
    wake: Condvar,
}

pub(crate) struct Live {
    shared: Arc<Shared>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Live {
    /// Without a worker (no mpv, or no thread) every caller reads directly.
    pub(crate) fn start(mpv: Option<&Mpv>) -> Self {
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot {
                values: None,
                epoch: 0,
                wanted_until: None,
                stop: false,
            }),
            wake: Condvar::new(),
        });
        let worker = mpv
            .and_then(|mpv| mpv.create_client(None).ok())
            .and_then(|client| {
                // Property reads need no events; an unread queue would only fill.
                let _ = client.disable_all_events();
                let shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name("nova-player-live".into())
                    .spawn(move || run(&shared, &client))
                    .ok()
            });
        Self {
            shared,
            worker: Mutex::new(worker),
        }
    }

    /// The latest snapshot, or `None` when there is none from after the last
    /// change. Keeps the worker going.
    pub(crate) fn current(&self) -> Option<Arc<Values>> {
        self.worker.lock().unwrap().as_ref()?;
        let now = Instant::now();
        let mut slot = self.shared.slot.lock().unwrap();
        if slot.wanted_until.is_none_or(|until| until < now) {
            // It slept: whatever it last saw says nothing about now.
            slot.values = None;
            self.shared.wake.notify_one();
        }
        slot.wanted_until = Some(now + IDLE_AFTER);
        slot.values.clone()
    }

    /// The canvas of the latest snapshot, even one from before a change: its
    /// margins only place subtitles, and the next snapshot follows shortly.
    pub(crate) fn canvas(&self) -> Option<[f64; 3]> {
        self.worker.lock().unwrap().as_ref()?;
        let slot = self.shared.slot.lock().unwrap();
        slot.values.as_ref().map(|values| values.canvas)
    }

    /// The change count a direct read starts under, for [`Live::offer`].
    pub(crate) fn epoch(&self) -> u64 {
        self.shared.slot.lock().unwrap().epoch
    }

    /// Keep a direct read begun after the last change as the latest snapshot.
    /// After a seek or pause about nine callers in one tick each read all of
    /// mpv again on the UI thread until the worker caught up; now the first
    /// read serves the rest. A change since the read began voids it.
    pub(crate) fn offer(&self, epoch: u64, values: Arc<Values>) {
        if self.worker.lock().unwrap().is_none() {
            return;
        }
        let mut slot = self.shared.slot.lock().unwrap();
        if slot.epoch == epoch && slot.values.is_none() {
            slot.values = Some(values);
        }
    }

    /// Playback was just changed from this side. Call after the change.
    pub(crate) fn touch(&self) {
        let mut slot = self.shared.slot.lock().unwrap();
        slot.epoch += 1;
        slot.values = None;
        self.shared.wake.notify_one();
    }

    /// Ends the worker, which releases its mpv client. Callers read directly
    /// from then on.
    pub(crate) fn stop(&self) {
        self.shared.slot.lock().unwrap().stop = true;
        self.shared.wake.notify_one();
        let worker = self.worker.lock().unwrap().take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(shared: &Shared, mpv: &Mpv) {
    let mut slot = shared.slot.lock().unwrap();
    loop {
        if slot.stop {
            return;
        }
        if slot.wanted_until.is_none_or(|until| until < Instant::now()) {
            slot = shared.wake.wait(slot).unwrap();
            continue;
        }
        let epoch = slot.epoch;
        drop(slot);
        let values = Arc::new(Values::read(mpv));
        slot = shared.slot.lock().unwrap();
        if slot.epoch != epoch {
            continue;
        }
        slot.values = Some(values);
        slot = shared.wake.wait_timeout(slot, PERIOD).unwrap().0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mpv() -> Mpv {
        Mpv::with_initializer(|init| {
            init.set_property("config", false)?;
            init.set_property("vo", "null")?;
            init.set_property("ao", "null")
        })
        .unwrap()
    }

    fn settled(live: &Live) -> Arc<Values> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(values) = live.current() {
                return values;
            }
            assert!(Instant::now() < deadline, "no snapshot");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_change_voids_the_snapshot_until_it_is_read_again() {
        let mpv = mpv();
        let live = Live::start(Some(&mpv));
        assert!(live.current().is_none());
        assert_eq!(settled(&live).pause, Some(false));
        assert_eq!(settled(&live).path, "");
        for paused in [true, false, true] {
            mpv.set_property("pause", paused).unwrap();
            live.touch();
            assert_eq!(settled(&live).pause, Some(paused));
        }
    }

    #[test]
    fn without_mpv_callers_read_directly() {
        let live = Live::start(None);
        live.touch();
        assert!(live.current().is_none());
        assert!(live.canvas().is_none());
    }

    #[test]
    fn only_a_playing_position_is_carried_forward() {
        let mut values = Values::read(&mpv());
        assert_eq!(values.position(), None);
        values.time_pos = Some(10.0);
        values.pause = Some(false);
        values.speed = Some(2.0);
        let after = |values: &Values, ms| values.position_after(Duration::from_millis(ms));
        assert_eq!(after(&values, 100), Some(10.2));
        // A worker stuck behind a stalled core must not run the clock away.
        assert_eq!(after(&values, 60_000), Some(10.8));
        values.duration = Some(10.1);
        assert_eq!(after(&values, 100), Some(10.1));
        values.paused_for_cache = Some(true);
        assert_eq!(after(&values, 100), Some(10.0));
        values.paused_for_cache = None;
        values.pause = Some(true);
        assert_eq!(after(&values, 100), Some(10.0));
    }
}
