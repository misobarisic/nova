//! What the controller knows: offers, pending starts, polling and recovery.
use super::*;

#[derive(Default, Debug, PartialEq)]
pub(super) enum Role {
    #[default]
    Idle,
    Local,
    Remote,
}

pub(super) type RemoteLookupRows = Vec<(StreamUi, u64)>;

pub(super) struct RemoteLookupBatch {
    pub(super) remaining: usize,
    pub(super) rows: Vec<Option<RemoteLookupRows>>,
    pub(super) done: Option<Completion>,
}

impl RemoteLookupBatch {
    pub(super) fn push(
        &mut self,
        index: usize,
        rows: RemoteLookupRows,
    ) -> Option<(RemoteLookupRows, Completion)> {
        if self.done.is_none() || self.rows.get(index)?.is_some() {
            return None;
        }
        self.rows[index] = Some(rows);
        self.remaining -= 1;
        if self.remaining != 0 {
            return None;
        }
        let rows = self
            .rows
            .iter_mut()
            .flat_map(|row| row.take().unwrap_or_default())
            .collect();
        Some((rows, self.done.take()?))
    }
}

pub(super) struct Offer {
    pub(super) peer: String,
    pub(super) media: MediaIdentity,
    pub(super) stream: StreamUi,
    pub(super) created: Instant,
    pub(super) settings_generation: u64,
    pub(super) addon_generation: u64,
    pub(super) retry_session: Option<(SessionId, u64)>,
}

pub(super) struct CachedRemoteLookup {
    pub(super) media: MediaIdentity,
    pub(super) offers: Vec<PlaybackOffer>,
    pub(super) started: Instant,
}

pub(super) struct PendingReplacement {
    pub(super) token: String,
    pub(super) offer: String,
    pub(super) session: Option<SessionId>,
    pub(super) scene: Option<SceneStart>,
}

/// The opaque offer is content-bound by the receiver lookup, and only that
/// exact Start response may bind its newly allocated session. Display titles
/// in later snapshots are deliberately never used as content identifiers.
pub(super) struct SceneStart {
    pub(super) media: MediaIdentity,
    pub(super) position: f64,
    pub(super) offer: String,
    pub(super) profile: profiles::Context,
}

pub(super) struct RemoteSceneResume {
    pub(super) start: SceneStart,
    pub(super) session: Option<SessionId>,
    pub(super) created: Instant,
    dismissed_resume: bool,
}

impl RemoteSceneResume {
    pub(super) fn new(start: SceneStart) -> Self {
        Self {
            start,
            session: None,
            created: Instant::now(),
            dismissed_resume: false,
        }
    }
    pub(super) fn accept_start(
        &mut self,
        offer: &str,
        expected: Option<SessionId>,
        snapshot: &PlaybackSnapshot,
    ) -> bool {
        if self.start.offer != offer
            || self.start.profile != profiles::active_context()
            || !profiles::is_current(&self.start.profile)
            || !snapshot.ready
            || snapshot.role != PlaybackRole::Local
            || snapshot.session.is_none()
            || snapshot.session == expected
            || matches!(
                snapshot.phase,
                PlaybackPhase::Idle | PlaybackPhase::Ended | PlaybackPhase::Failed
            )
        {
            return false;
        }
        self.session = snapshot.session;
        true
    }
}

/// Discovery and control share retry policy, but keep independent attempt clocks.
/// A live controller must not speed up a whole paired-device fan-out.
#[derive(Default)]
pub(super) struct PeerPoll {
    pub(super) attempted: Option<Instant>,
    pub(super) failures: u8,
    /// Start of the first attempt of the current run of failures.
    pub(super) failing_since: Option<Instant>,
    pub(super) snapshot: Option<PlaybackSnapshot>,
}

impl PeerPoll {
    pub(super) fn retry_delay(&self) -> Duration {
        Duration::from_secs(match self.failures {
            0 => 0,
            1 => 5,
            2 => 15,
            3 => 30,
            _ => 60,
        })
    }

    pub(super) fn ready(&self, now: Instant) -> bool {
        poll_due(self.attempted, now, self.retry_delay())
    }

    /// Open controls watch one device the user is waiting for, so they retry
    /// far sooner than the discovery fan-out.
    pub(super) fn control_retry_delay(&self, now: Instant) -> Duration {
        if self.failures == 0 {
            return Duration::ZERO;
        }
        let failing = self.failing_for(now);
        if failing < RECONNECT_WINDOW {
            Duration::from_secs(1)
        } else if failing < RECONNECT_WINDOW * 2 {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(10)
        }
    }

    fn failing_for(&self, now: Instant) -> Duration {
        self.failing_since
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at))
    }

    pub(super) fn complete(&mut self, snapshot: Option<PlaybackSnapshot>) {
        if snapshot.as_ref().is_some_and(|snapshot| snapshot.ready) {
            self.recovered();
        } else {
            self.failures = self.failures.saturating_add(1);
            if self.failing_since.is_none() {
                self.failing_since = self.attempted;
            }
        }
        self.snapshot = snapshot;
    }

    pub(super) fn recovered(&mut self) {
        self.failures = 0;
        self.failing_since = None;
    }
}

/// How long a lost or resumed connection is retried quickly. iroh needs about
/// 20 seconds to notice by itself that its relay died while the phone slept.
pub(super) const RECONNECT_WINDOW: Duration = Duration::from_secs(30);

/// How long a device that has not answered yet reads as still connecting.
const FIRST_CONNECT_GRACE: Duration = Duration::from_secs(12);

pub(super) const RECOVERY_POLL: Duration = Duration::from_secs(5);

pub(super) fn poll_due(at: Option<Instant>, now: Instant, interval: Duration) -> bool {
    at.is_none_or(|at| now.saturating_duration_since(at) >= interval)
}

fn control_poll_interval(paused: bool, interacting: bool) -> Duration {
    if paused && !interacting {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(250)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DiscoveryView {
    #[default]
    Hidden,
    Home,
    Picker,
}

impl DiscoveryView {
    pub(super) fn interval(self, playing: bool) -> Option<Duration> {
        match self {
            Self::Hidden => None,
            Self::Home if !playing => Some(Duration::from_secs(30)),
            _ => Some(Duration::from_secs(5)),
        }
    }
}

#[derive(Default)]
pub(in crate::app) struct State {
    pub(super) role: Role,
    pub(in crate::app) receiver_videos: Vec<Video>,
    pub(in crate::app) screenshot_saved: bool,
    pub(in crate::app) screenshot_failed: bool,
    pub(super) sequence: u64,
    pub(super) session: Option<SessionId>,
    pub(in crate::app) start_context: Option<MediaIdentity>,
    pub(in crate::app) start_retry: Option<playback::RemoteRetry>,
    pub(in crate::app) start_stream: Option<playback::SelectedStream>,
    pub(super) offers: HashMap<String, Offer>,
    pub(super) offer_sequence: u64,
    pub(super) target: String,
    pub(super) generation: u64,
    pub(super) snapshot: Option<PlaybackSnapshot>,
    pub(super) remote_offers: Vec<PlaybackOffer>,
    pub(super) current_offers_session: Option<SessionId>,
    pub(super) selector_lookups: HashMap<String, CachedRemoteLookup>,
    pub(super) selector_engine: Option<std::sync::Weak<nova_sync::SyncEngine>>,
    pub(super) visible_offers: Vec<PlaybackOffer>,
    pub(super) visible_media: Option<MediaIdentity>,
    pub(super) scene_resume: Option<RemoteSceneResume>,
    pub(super) remote_filter: usize,
    pub(super) remote_page: usize,
    pub(super) queued: VecDeque<Request>,
    pub(super) in_flight: bool,
    pub(super) lookup_in_flight: bool,
    pub(super) queue_revision: u64,
    pub(super) discovery_running: bool,
    pub(super) discovery_at: Option<Instant>,
    pub(super) discovery_view: DiscoveryView,
    pub(super) discovery_forced: bool,
    pub(super) discovery_token: u64,
    pub(super) discovered: HashMap<String, PeerPoll>,
    /// Set in the background; the first foreground tick opens the window.
    pub(super) resuming: bool,
    pub(super) recovery_until: Option<Instant>,
    pub(super) polling_engine: Option<std::sync::Weak<nova_sync::SyncEngine>>,
    pub(super) control_poll: PeerPoll,
    pub(super) interacting_until: Option<Instant>,
    pub(super) replacement: Option<PendingReplacement>,
    pub(super) preview_owner: Option<String>,
    pub(super) preview_epoch: u64,
    pub(super) preview_connection: u64,
    pub(super) preview_seen: Option<Instant>,
}

impl State {
    pub(super) fn queue_stop_request(&mut self) -> Option<Request> {
        let snapshot = self.snapshot.as_ref()?;
        let queue = snapshot.queue.as_ref()?;
        let request = Request::QueueStop {
            profile_id: queue.profile_id.clone(),
            run_id: queue.run_id,
            expected_session: snapshot.session,
        };
        self.queue_revision = self.queue_revision.wrapping_add(1);
        self.lookup_in_flight = false;
        self.queued.clear();
        self.queued.push_front(request.clone());
        Some(request)
    }
    pub(super) fn scene_resume_command(&mut self, snapshot: &PlaybackSnapshot) -> Option<Request> {
        let mut pending = self.scene_resume.take()?;
        if pending.start.profile != profiles::active_context()
            || !profiles::is_current(&pending.start.profile)
            || pending.created.elapsed() > Duration::from_secs(120)
            || !snapshot.ready
            || snapshot.role != PlaybackRole::Local
        {
            return None;
        }
        let Some(session) = pending.session else {
            self.scene_resume = Some(pending);
            return None;
        };
        if snapshot.session != Some(session)
            || matches!(
                snapshot.phase,
                PlaybackPhase::Idle | PlaybackPhase::Ended | PlaybackPhase::Failed
            )
        {
            return None;
        }
        if snapshot.resume_prompt {
            let dismiss = !pending.dismissed_resume && snapshot.capabilities.resume;
            pending.dismissed_resume |= dismiss;
            self.scene_resume = Some(pending);
            return dismiss.then_some(Request::Command {
                session,
                action: PlaybackAction::Resume(false),
            });
        }
        if snapshot.capabilities.seek {
            return Some(Request::Command {
                session,
                action: PlaybackAction::SeekAbsolute(pending.start.position),
            });
        }
        self.scene_resume = Some(pending);
        None
    }

    pub(super) fn control_request_due(&self, now: Instant) -> bool {
        let interacting = self.interacting_until.is_some_and(|until| now < until);
        let interval = control_poll_interval(
            self.snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.paused),
            interacting,
        );
        !self.queued.is_empty()
            || poll_due(
                self.control_poll.attempted,
                now,
                interval.max(self.control_poll.control_retry_delay(now)),
            )
    }

    /// Start the quick discovery window on the first tick after a return. The
    /// clock may run or stand still in the background, so it cannot start there.
    pub(super) fn begin_recovery(&mut self, now: Instant) -> bool {
        if !std::mem::take(&mut self.resuming) {
            return false;
        }
        self.recovery_until = Some(now + RECONNECT_WINDOW);
        true
    }

    pub(super) fn recovering(&self, now: Instant) -> bool {
        self.recovery_until.is_some_and(|until| now < until)
    }

    pub(super) fn discovery_interval(&self, playing: bool, now: Instant) -> Option<Duration> {
        let interval = self.discovery_view.interval(playing)?;
        Some(if self.recovering(now) {
            interval.min(RECOVERY_POLL)
        } else {
            interval
        })
    }

    /// Whether a failed poll still reads as connecting rather than as an error.
    pub(super) fn connecting(&self, now: Instant) -> bool {
        let grace = if self.snapshot.is_some() {
            RECONNECT_WINDOW
        } else {
            FIRST_CONNECT_GRACE
        };
        self.control_poll.failing_for(now) < grace
    }

    pub(super) fn reconcile_polling_engine(&mut self, engine: &Arc<nova_sync::SyncEngine>) -> bool {
        if self
            .polling_engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|previous| Arc::ptr_eq(&previous, engine))
        {
            return false;
        }
        self.polling_engine = Some(Arc::downgrade(engine));
        self.invalidate_polling_engine();
        true
    }

    pub(super) fn invalidate_polling_engine(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.queued.clear();
        self.in_flight = false;
        self.lookup_in_flight = false;
        self.snapshot = None;
        self.remote_offers.clear();
        self.current_offers_session = None;
        self.visible_offers.clear();
        self.visible_media = None;
        self.scene_resume = None;
        self.replacement = None;
        self.control_poll = PeerPoll::default();
        self.discovered.clear();
        self.discovery_at = None;
        // Keep the running guard until the old fan-out completes. Its engine
        // check rejects the result without allowing overlapping fan-outs.
    }

    pub(super) fn discovery_peers(
        &mut self,
        peers: &[String],
        now: Instant,
        force: bool,
    ) -> Vec<String> {
        self.discovered.retain(|peer, _| peers.contains(peer));
        let recovering = self.recovering(now);
        let mut due = peers
            .iter()
            .filter(|peer| {
                force
                    || self.discovered.get(*peer).is_none_or(|poll| {
                        poll.ready(now)
                            || (recovering && poll_due(poll.attempted, now, RECOVERY_POLL))
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        // Oldest attempts first keeps paired devices beyond the fan-out cap
        // from starving, while retaining the latest status for skipped peers.
        due.sort_by_key(|peer| self.discovered.get(peer).and_then(|poll| poll.attempted));
        due.truncate(32);
        for peer in &due {
            self.discovered.entry(peer.clone()).or_default().attempted = Some(now);
        }
        due
    }

    pub(super) fn cached_selector_offers(
        &self,
        target: &str,
        media: &MediaIdentity,
    ) -> Option<Vec<PlaybackOffer>> {
        let cached = self.selector_lookups.get(target)?;
        (cached.media == *media && cached.started.elapsed() < Duration::from_secs(300))
            .then(|| cached.offers.clone())
    }

    pub(super) fn reconcile_selector_cache(&mut self, engine: &Arc<nova_sync::SyncEngine>) {
        let same_engine = self
            .selector_engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|previous| Arc::ptr_eq(&previous, engine));
        if !same_engine {
            self.selector_lookups.clear();
            self.selector_engine = Some(Arc::downgrade(engine));
        }
        let peers = engine.peers();
        self.selector_lookups.retain(|peer, cached| {
            peers.contains(peer) && cached.started.elapsed() < Duration::from_secs(300)
        });
    }

    /// Background the controller without leaving it: stale responses are
    /// dropped by the generation bump, and nothing stays marked in flight, so
    /// the first poll after returning starts afresh. Returns
    /// every device whose connection must be dropped: one kept across sleep
    /// looks alive but is dead, and would hold up the first poll.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(in crate::app) fn suspend_controller(&mut self) -> Vec<String> {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = false;
        self.lookup_in_flight = false;
        self.queued.clear();
        self.scene_resume = None;
        self.interacting_until = None;
        self.control_poll = PeerPoll::default();
        // Reject a fan-out still running over the old connections, and keep the
        // last known devices while making each of them due at once.
        self.discovery_token = self.discovery_token.wrapping_add(1);
        self.discovery_running = false;
        self.discovery_at = None;
        self.recovery_until = None;
        self.resuming = true;
        let mut peers = Vec::new();
        for (peer, poll) in &mut self.discovered {
            poll.attempted = None;
            poll.recovered();
            peers.push(peer.clone());
        }
        if !self.target.is_empty() && !peers.contains(&self.target) {
            peers.push(self.target.clone());
        }
        peers
    }

    pub(in crate::app) fn can_play_locally(&self) -> bool {
        self.role != Role::Remote
    }
    pub(in crate::app) fn begin(&mut self) {
        self.sequence = SESSION_SEQUENCE
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        self.session = Some(SessionId {
            epoch: *BOOT,
            sequence: self.sequence,
        });
        self.role = Role::Local;
    }
    pub(in crate::app) fn ended(&mut self) {
        if self.role == Role::Local {
            self.role = Role::Idle;
        }
        self.session = None;
        self.preview_owner = None;
        self.preview_seen = None;
        self.receiver_videos.clear();
        self.screenshot_saved = false;
        self.screenshot_failed = false;
    }
}
