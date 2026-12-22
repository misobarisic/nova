//! Android: asks for the display's highest refresh rate while the interface
//! moves (`nova_android::frame_rate`). The player asks for its video's rate
//! itself and always wins.
use crate::AppWindow;
use nova_android::frame_rate::{MotionRate, highest};
use std::cell::RefCell;
use std::time::{Duration, Instant};

thread_local! {
    static MOTION: RefCell<MotionRate> = RefCell::default();
    static STILL: slint::Timer = slint::Timer::default();
}

/// Called after every rendered frame.
pub(super) fn rendered(app: &slint::Weak<AppWindow>) {
    // The player switches between the video's rate and the display's own.
    if app.upgrade().is_none_or(|app| app.get_player_open()) {
        return;
    }
    if !MOTION.with_borrow_mut(|motion| motion.frame(Instant::now())) {
        return;
    }
    if let Some(rate) = highest() {
        crate::player::set_ui_frame_rate(Some(rate));
    }
    STILL.with(|timer| {
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            || {
                if MOTION.with_borrow_mut(|motion| motion.settled(Instant::now())) {
                    crate::player::set_ui_frame_rate(None);
                    STILL.with(slint::Timer::stop);
                }
            },
        );
    });
}
