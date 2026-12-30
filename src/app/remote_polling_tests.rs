//! Timing policy is tested with explicit monotonic instants, without sleeping
//! or depending on discovery network availability.
use super::*;

#[test]
fn controls_poll_playing_and_interacting_at_250ms_but_paused_at_one_second() {
    let now = Instant::now();
    let mut state = State {
        snapshot: Some(PlaybackSnapshot {
            paused: true,
            ..Default::default()
        }),
        control_poll: PeerPoll {
            attempted: Some(now),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(!state.control_request_due(now + Duration::from_millis(999)));
    assert!(state.control_request_due(now + Duration::from_secs(1)));
    state.snapshot.as_mut().unwrap().paused = false;
    assert!(!state.control_request_due(now + Duration::from_millis(249)));
    assert!(state.control_request_due(now + Duration::from_millis(250)));
    state.snapshot.as_mut().unwrap().paused = true;
    state.interacting_until = Some(now + Duration::from_secs(1));
    assert!(state.control_request_due(now + Duration::from_millis(250)));
    assert!(!state.control_request_due(now + Duration::from_millis(249)));
    state.interacting_until = Some(now);
    assert!(!state.control_request_due(now + Duration::from_millis(250)));
}

#[test]
fn queued_commands_bypass_paused_cadence_and_offline_backoff() {
    let now = Instant::now();
    let mut state = State {
        snapshot: Some(PlaybackSnapshot {
            paused: true,
            ..Default::default()
        }),
        control_poll: PeerPoll {
            attempted: Some(now),
            failures: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(!state.control_request_due(now));
    state.queued.push_back(Request::Command {
        session: SessionId {
            epoch: 1,
            sequence: 1,
        },
        action: PlaybackAction::TogglePause,
    });
    assert!(state.control_request_due(now));
}

#[test]
fn home_and_picker_have_independent_visibility_and_session_cadence() {
    assert_eq!(DiscoveryView::Hidden.interval(false), None);
    assert_eq!(DiscoveryView::Hidden.interval(true), None);
    assert_eq!(
        DiscoveryView::Home.interval(false),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        DiscoveryView::Home.interval(true),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        DiscoveryView::Picker.interval(false),
        Some(Duration::from_secs(5))
    );
    let now = Instant::now();
    assert!(poll_due(None, now, Duration::from_secs(30)));
    assert!(!poll_due(
        Some(now),
        now + Duration::from_secs(29),
        Duration::from_secs(30)
    ));
    assert!(poll_due(
        Some(now),
        now + Duration::from_secs(30),
        Duration::from_secs(30)
    ));
}

#[test]
fn offline_peer_backoff_caps_at_one_minute_and_ready_success_resets_it() {
    let now = Instant::now();
    let mut poll = PeerPoll::default();
    for seconds in [5, 15, 30, 60, 60] {
        poll.attempted = Some(now);
        poll.complete(None);
        assert_eq!(poll.retry_delay(), Duration::from_secs(seconds));
        assert!(!poll.ready(now + Duration::from_secs(seconds - 1)));
        assert!(poll.ready(now + Duration::from_secs(seconds)));
    }
    poll.complete(Some(PlaybackSnapshot {
        ready: false,
        ..Default::default()
    }));
    assert_eq!(poll.retry_delay(), Duration::from_secs(60));
    poll.complete(Some(PlaybackSnapshot {
        ready: true,
        ..Default::default()
    }));
    assert_eq!(poll.failures, 0);
    assert!(poll.ready(now));
}

#[test]
fn discovery_preserves_skipped_status_bypasses_backoff_and_prunes_membership() {
    let now = Instant::now();
    let mut state = State::default();
    let peers = vec!["online".to_owned(), "offline".to_owned()];
    state.discovered.insert(
        "online".into(),
        PeerPoll {
            attempted: Some(now),
            snapshot: Some(PlaybackSnapshot {
                ready: true,
                title: "Movie".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    state.discovered.insert(
        "offline".into(),
        PeerPoll {
            attempted: Some(now),
            failures: 4,
            ..Default::default()
        },
    );
    assert_eq!(
        state.discovery_peers(&peers, now + Duration::from_secs(5), false),
        vec!["online"]
    );
    assert_eq!(
        state.discovered["online"].snapshot.as_ref().unwrap().title,
        "Movie"
    );
    assert_eq!(
        state
            .discovery_peers(&peers, now + Duration::from_secs(6), true)
            .len(),
        2
    );
    state.discovery_peers(&peers[..1], now + Duration::from_secs(7), false);
    assert!(!state.discovered.contains_key("offline"));
}

#[test]
fn discovery_cap_rotates_oldest_attempts_without_forgetting_live_status() {
    let now = Instant::now();
    let peers = (0..70).map(|i| format!("peer-{i:02}")).collect::<Vec<_>>();
    let mut state = State::default();
    assert_eq!(state.discovery_peers(&peers, now, false), peers[..32]);
    let snapshot = PlaybackSnapshot {
        ready: true,
        ..Default::default()
    };
    state
        .discovered
        .get_mut(&peers[0])
        .unwrap()
        .complete(Some(snapshot.clone()));
    assert_eq!(
        state.discovery_peers(&peers, now + Duration::from_secs(5), false),
        peers[32..64]
    );
    let third = state.discovery_peers(&peers, now + Duration::from_secs(10), false);
    assert_eq!(&third[..6], &peers[64..]);
    assert_eq!(third.len(), 32);
    assert_eq!(state.discovered[&peers[0]].snapshot, Some(snapshot));
}

#[test]
fn engine_invalidation_retires_commands_and_lookup_generation_but_keeps_fanout_guard() {
    let mut state = State {
        generation: 9,
        role: Role::Remote,
        target: "receiver".into(),
        in_flight: true,
        lookup_in_flight: true,
        discovery_running: true,
        discovery_at: Some(Instant::now()),
        snapshot: Some(PlaybackSnapshot::default()),
        ..Default::default()
    };
    state.queued.push_back(Request::Snapshot);
    state
        .discovered
        .insert("receiver".into(), PeerPoll::default());
    let lookup_generation = state.generation;
    state.invalidate_polling_engine();
    assert_ne!(state.generation, lookup_generation);
    assert!(state.queued.is_empty());
    assert!(!state.in_flight);
    assert!(!state.lookup_in_flight);
    assert!(state.snapshot.is_none());
    assert!(state.discovery_at.is_none());
    assert!(state.discovered.is_empty());
    assert!(
        state.discovery_running,
        "An obsolete fan-out must finish before another starts"
    );
    assert_eq!(state.target, "receiver");
    assert_eq!(state.role, Role::Remote);
}

#[test]
fn open_controls_retry_quickly_before_backing_off_to_ten_seconds() {
    let start = Instant::now();
    let mut state = State::default();
    let at = |seconds| start + Duration::from_secs(seconds);
    for (attempt, delay) in [
        (0, 1),
        (10, 1),
        (28, 1),
        (31, 5),
        (54, 5),
        (61, 10),
        (900, 10),
    ] {
        state.control_poll.attempted = Some(at(attempt));
        state.control_poll.complete(None);
        let due = at(attempt + delay);
        assert!(!state.control_request_due(due - Duration::from_millis(500)));
        assert!(state.control_request_due(due), "attempt at {attempt}s");
    }
    state.control_poll.complete(Some(PlaybackSnapshot {
        ready: true,
        ..Default::default()
    }));
    assert_eq!(
        state.control_poll.control_retry_delay(at(901)),
        Duration::ZERO
    );
    // A later outage gets its own quick window.
    state.control_poll.attempted = Some(at(2000));
    state.control_poll.complete(None);
    assert!(state.control_request_due(at(2001)));
}

#[test]
fn a_lost_connection_reads_as_connecting_longer_than_a_first_connection() {
    let start = Instant::now();
    let mut state = State::default();
    state.control_poll.attempted = Some(start);
    state.control_poll.complete(None);
    assert!(state.connecting(start + Duration::from_secs(11)));
    assert!(!state.connecting(start + Duration::from_secs(12)));
    state.snapshot = Some(PlaybackSnapshot::default());
    assert!(state.connecting(start + Duration::from_secs(29)));
    assert!(!state.connecting(start + Duration::from_secs(30)));
}

#[test]
fn returning_polls_every_known_device_at_once_and_keeps_retrying_quickly() {
    let now = Instant::now();
    let peers = vec!["offline".to_owned(), "online".to_owned()];
    let live = PlaybackSnapshot {
        ready: true,
        ..Default::default()
    };
    let mut state = State {
        target: "online".into(),
        discovery_view: DiscoveryView::Home,
        discovery_running: true,
        discovery_token: 3,
        discovery_at: Some(now),
        ..Default::default()
    };
    for (peer, failures, snapshot) in [("offline", 4, None), ("online", 0, Some(live.clone()))] {
        let poll = PeerPoll {
            attempted: Some(now),
            failures,
            snapshot,
            ..Default::default()
        };
        state.discovered.insert(peer.into(), poll);
    }
    let mut dropped = state.suspend_controller();
    dropped.sort();
    assert_eq!(dropped, peers, "every stale connection is dropped once");
    assert_ne!(state.discovery_token, 3, "the old fan-out must be ignored");
    assert!(!state.discovery_running && state.discovery_at.is_none());
    assert_eq!(state.discovered["online"].snapshot, Some(live));

    assert!(state.begin_recovery(now));
    assert!(!state.begin_recovery(now), "one window per return");
    assert_eq!(state.discovery_peers(&peers, now, false).len(), 2);
    for _ in 0..4 {
        state.discovered.get_mut("offline").unwrap().complete(None);
    }
    let soon = now + Duration::from_secs(5);
    assert_eq!(state.discovery_interval(false, soon), Some(RECOVERY_POLL));
    assert!(state.discovery_peers(&peers[..1], soon, false) == peers[..1]);
    let later = now + RECONNECT_WINDOW;
    assert_eq!(
        state.discovery_interval(false, later),
        Some(Duration::from_secs(30))
    );
    assert!(state.discovery_peers(&peers[..1], later, false).is_empty());
}

#[test]
fn a_device_that_has_not_answered_is_not_shown_as_offline() {
    let mut poll = PeerPoll::default();
    let status = |poll: &PeerPoll| device_row(None, Some(poll), "peer".into()).status;
    assert_eq!(status(&poll), "Connecting…");
    poll.complete(None);
    assert_eq!(status(&poll), "Open Nova to connect");
    poll.complete(Some(PlaybackSnapshot {
        ready: true,
        ..Default::default()
    }));
    assert_eq!(status(&poll), "Available");
}
