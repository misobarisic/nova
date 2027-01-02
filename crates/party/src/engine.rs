//! Deterministic host authority and wait-together state machine.
use crate::*;
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// Longer than one request timeout plus the report cadence, so a single slow
/// or timed-out heartbeat does not flap a member into "disconnected" and hold
/// everyone else.
pub(crate) const DISCONNECTED_MS: u64 = 4_000;
// One 2.5 s request timeout plus a 500 ms report cadence, with margin.
const _: () = assert!(DISCONNECTED_MS >= 2_500 + 500 + 500);
const DISCONNECT_GRACE_MS: u64 = 10_000;
/// Members unseen this long are hidden from the People list and stop counting
/// toward the member limit. Identities are ephemeral, so a crashed or
/// restarted app leaves such ghosts behind; they revive on their next report.
pub(crate) const DORMANT_MS: u64 = 5 * 60 * 1_000;
const STALL_DEBOUNCE_MS: u64 = 800;
/// A guest whose player has not loaded the selection for this long (idle in
/// the source picker, a source that never starts) stops holding the room.
/// Loaded-but-buffering guests keep holding: that is what waiting is for.
/// Readiness re-admits them, like a late joiner.
const UNLOADED_HOLD_MS: u64 = 30_000;
const RECOVER_MS: u64 = 500;
/// A room ends once its host has been silent this long (sliding), or at the
/// absolute cap below. The host's heartbeat keeps a marathon alive.
pub(crate) const ROOM_IDLE_MS: u64 = 4 * 60 * 60 * 1_000;
pub(crate) const ROOM_MAX_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
/// Validity of one issued invite. The host can issue a fresh one at any time;
/// guests reject tickets further than ~65 minutes out, so this never grows.
pub(crate) const INVITE_LIFETIME_MS: u64 = 60 * 60 * 1_000;
const MAX_ADMISSIONS: usize = 64;
/// A host report lagging the shared clock inside this window is a micro-stall
/// of the host's own player; the clock follows it instead of making the host
/// skip ahead. Larger gaps are real stalls or seeks and keep normal handling.
const HOST_REANCHOR_MIN_S: f64 = 0.75;
const HOST_REANCHOR_MAX_S: f64 = 3.0;

pub(crate) struct Member {
    pub participant: Participant,
    report: LocalReport,
    last_seen: u64,
    pub last_sequence: u64,
    last_control_sequence: u64,
    last_control_at: Option<u64>,
    last_report_at: Option<u64>,
    admitted: bool,
    stalled: bool,
    bad_since: Option<u64>,
    recovered_since: Option<u64>,
}

pub(crate) struct HostRoom {
    pub snapshot: RoomSnapshot,
    pub capability: [u8; 32],
    pub created: u64,
    pub members: BTreeMap<String, Member>,
    revoked: BTreeSet<String>,
    /// Capabilities replaced after a kick. They still authenticate members
    /// already in the room, but never admit a new endpoint: a kicked guest's
    /// copy of the invite cannot rejoin under a fresh identity.
    retired_capabilities: Vec<[u8; 32]>,
    intended_paused: bool,
    held: bool,
    admissions: usize,
    /// Host-monotonic deadline of the most recently issued invite.
    invite_until: u64,
}

pub(crate) fn media_matches(expected: &MediaIdentity, actual: Option<&MediaIdentity>) -> bool {
    actual.is_some_and(|actual| {
        !expected.title_id.is_empty()
            && actual.media_type == expected.media_type
            && actual.title_id == expected.title_id
            && actual.episode_id == expected.episode_id
    })
}

pub(crate) fn duration_matches(expected: f64, actual: f64) -> bool {
    actual.is_finite() && actual > 0.0 && (expected - actual).abs() <= 3.0
}

pub(crate) fn valid_identity(media: &MediaIdentity) -> bool {
    [
        &media.media_type,
        &media.title_id,
        &media.episode_id,
        &media.title,
        &media.episode,
    ]
    .iter()
    .all(|s| s.len() <= 256 && !s.contains('\0'))
        && !media.title_id.is_empty()
        && !media.title_id.contains("://")
        && !media.episode_id.contains("://")
}

pub(crate) fn validate_media(media: &PartyMedia) -> Result<()> {
    ensure!(
        valid_identity(&media.identity),
        "invalid party media identity"
    );
    ensure!(
        media.duration.is_finite() && media.duration > 0.0 && media.duration <= 604_800.0,
        "a finite, seekable media duration is required"
    );
    Ok(())
}

pub(crate) fn validate_report(report: &LocalReport) -> Result<()> {
    ensure!(
        [report.position, report.duration, report.buffered_ahead]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0 && *v <= 604_800.0),
        "invalid player report"
    );
    ensure!(
        report.error.as_ref().is_none_or(|s| s.len() <= 256),
        "player error too long"
    );
    ensure!(
        report.media.as_ref().is_none_or(valid_identity),
        "invalid media identity"
    );
    Ok(())
}

pub(crate) fn valid_target_rate(rate: f64) -> bool {
    rate.is_finite() && (MIN_TARGET_RATE..=MAX_TARGET_RATE).contains(&rate)
}

fn commanded_rate(command: HostCommand, current: f64) -> Result<Option<f64>> {
    let rate = match command {
        HostCommand::SetRate(rate) => {
            ensure!(valid_target_rate(rate), "invalid party playback speed");
            rate
        }
        HostCommand::StepRate(direction) => {
            ensure!(
                matches!(direction, -1 | 1),
                "invalid party playback speed step"
            );
            (current + f64::from(direction) * TARGET_RATE_STEP)
                .clamp(MIN_TARGET_RATE, MAX_TARGET_RATE)
        }
        HostCommand::ResetRate => 1.0,
        _ => return Ok(None),
    };
    // Keep repeated steps exact and make slider and button commands agree.
    Ok(Some((rate * 20.0).round() / 20.0))
}

fn reason(
    media: &PartyMedia,
    generation: u64,
    target_rate: f64,
    report: &LocalReport,
) -> Option<String> {
    if report.generation != generation {
        return Some("waiting for current media".into());
    }
    if !media_matches(&media.identity, report.media.as_ref()) {
        return Some("choose the same title and episode".into());
    }
    if report.error.is_some() {
        // Provider/mpv errors may contain a source URL or credentials. Publish
        // only readiness, never the local diagnostic text.
        return Some("local source unavailable".into());
    }
    if report.ended {
        return Some("local media finished".into());
    }
    if !report.loaded {
        return Some("choose a local stream".into());
    }
    if !report.seekable {
        return Some("this source cannot seek".into());
    }
    if !duration_matches(media.duration, report.duration) {
        return Some("different media duration or edition".into());
    }
    if report.buffering
        || !report.ready
        || report.buffered_ahead
            < (BUFFER_READY_SECONDS * target_rate * CATCH_UP_MULTIPLIER)
                .min((report.duration - report.position).max(0.0))
    {
        return Some("buffering".into());
    }
    None
}

pub(crate) fn ready_for_media(
    media: &PartyMedia,
    generation: u64,
    target_rate: f64,
    report: &LocalReport,
) -> bool {
    reason(media, generation, target_rate, report).is_none()
}

impl Member {
    fn new(id: String, name: String, is_host: bool, now: u64) -> Self {
        Self {
            participant: Participant {
                source_fingerprint: None,
                id,
                name,
                is_host,
                connected: true,
                ready: false,
                buffering: false,
                position: 0.0,
                buffered_ahead: 0.0,
                reason: None,
            },
            report: LocalReport::default(),
            last_seen: now,
            last_sequence: 0,
            last_control_sequence: 0,
            last_control_at: None,
            last_report_at: None,
            admitted: is_host,
            stalled: false,
            bad_since: None,
            recovered_since: None,
        }
    }
}

impl HostRoom {
    pub fn new(
        room_id: String,
        host_id: String,
        capability: [u8; 32],
        media: PartyMedia,
        report: LocalReport,
        name: String,
        now: u64,
    ) -> Self {
        Self::with_media(room_id, host_id, capability, Some(media), report, name, now)
    }

    pub fn lobby(
        room_id: String,
        host_id: String,
        capability: [u8; 32],
        name: String,
        now: u64,
    ) -> Self {
        Self::with_media(
            room_id,
            host_id,
            capability,
            None,
            LocalReport::default(),
            name,
            now,
        )
    }

    fn with_media(
        room_id: String,
        host_id: String,
        capability: [u8; 32],
        media: Option<PartyMedia>,
        report: LocalReport,
        name: String,
        now: u64,
    ) -> Self {
        let paused = media.is_none();
        let mut host = Member::new(host_id.clone(), name, true, now);
        host.report = report.clone();
        let mut room = Self {
            snapshot: RoomSnapshot {
                role: PartyRole::Host,
                room_id,
                host_id: host_id.clone(),
                member_id: host_id.clone(),
                media,
                pending_media: None,
                generation: 1,
                revision: 1,
                control_policy: ControlPolicy::HostOnly,
                control_revision: 0,
                timeline: Timeline {
                    position: report.position,
                    anchor_ms: now + START_LEAD_MS,
                    paused,
                    target_rate: 1.0,
                },
                participants: Vec::new(),
                waiting: Vec::new(),
                wait_for_guests: true,
                connected: true,
                ended: false,
                error: None,
                clock_offset_ms: 0.0,
            },
            capability,
            created: now,
            members: BTreeMap::from([(host_id, host)]),
            revoked: BTreeSet::new(),
            retired_capabilities: Vec::new(),
            intended_paused: false,
            held: false,
            admissions: 1,
            invite_until: now + INVITE_LIFETIME_MS,
        };
        room.tick(now);
        room
    }

    /// Rooms expire by host silence (sliding) or by the absolute lifetime cap.
    /// The host's own process never times itself out otherwise: a suspended
    /// Android host merely pauses everyone until it returns; guests apply
    /// their own reachability timeout.
    fn expired(&self, now: u64) -> bool {
        let host_seen = self.members[&self.snapshot.host_id].last_seen;
        now.saturating_sub(self.created) >= ROOM_MAX_LIFETIME_MS
            || now.saturating_sub(host_seen) >= ROOM_IDLE_MS
    }

    fn dormant(member: &Member, now: u64) -> bool {
        !member.participant.is_host && now.saturating_sub(member.last_seen) > DORMANT_MS
    }

    fn active_members(&self, now: u64) -> usize {
        self.members
            .values()
            .filter(|member| !Self::dormant(member, now))
            .count()
    }

    /// Issue a new invite deadline; the service re-encodes the ticket with the
    /// same capability so earlier copies stay valid until their own expiry.
    pub fn renew_invite(&mut self, now: u64) -> Result<()> {
        self.tick(now);
        ensure!(!self.snapshot.ended, Refusal::Ended);
        self.invite_until = now + INVITE_LIFETIME_MS;
        Ok(())
    }

    /// Mark the room ended so connected guests learn it on their next
    /// heartbeat instead of waiting out their reconnect timeout.
    pub fn end(&mut self, reason: &str, now: u64) {
        self.snapshot.ended = true;
        self.snapshot.error = Some(reason.into());
        self.tick(now);
    }

    /// Authentication is checked after reading every frame, while holding the
    /// same lock as kick/leave. Queued work cannot cross a revocation.
    pub fn authorize(
        &self,
        room_id: &str,
        capability: &[u8; 32],
        peer: &str,
        now: u64,
    ) -> Result<()> {
        let matches = |expected: &[u8; 32]| {
            expected
                .iter()
                .zip(capability)
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0
        };
        let current = matches(&self.capability);
        let retired = self.retired_capabilities.iter().any(matches);
        ensure!(
            (current || (retired && self.members.contains_key(peer)))
                && room_id == self.snapshot.room_id,
            "invalid party capability"
        );
        ensure!(
            (!self.snapshot.ended || self.members.contains_key(peer)) && !self.expired(now),
            Refusal::Ended
        );
        ensure!(!self.revoked.contains(peer), Refusal::Revoked);
        Ok(())
    }

    pub fn join(&mut self, id: &str, name: String, sequence: u64, now: u64) -> Result<()> {
        ensure!(!self.snapshot.ended, Refusal::Ended);
        ensure!(id != self.snapshot.host_id, Refusal::OwnParty);
        if let Some(member) = self.members.get_mut(id) {
            if sequence > member.last_sequence {
                member.last_sequence = sequence;
                member.last_seen = now;
            }
            return Ok(());
        }
        ensure!(now < self.invite_until, Refusal::INVITE_EXPIRED);
        ensure!(
            self.active_members(now) < MAX_MEMBERS && self.admissions < MAX_ADMISSIONS,
            Refusal::Full
        );
        let mut member = Member::new(id.into(), name, false, now);
        member.last_sequence = sequence;
        self.members.insert(id.into(), member);
        self.admissions += 1;
        self.tick(now);
        Ok(())
    }

    pub fn report(&mut self, id: &str, report: LocalReport, sequence: u64, now: u64) -> Result<()> {
        validate_report(&report)?;
        // A dormant member returning after a long absence takes a seat again;
        // when others filled the room meanwhile it stays hidden rather than
        // pushing the People list past the member limit.
        let returning = self
            .members
            .get(id)
            .is_some_and(|member| Self::dormant(member, now));
        ensure!(
            !returning || self.active_members(now) < MAX_MEMBERS,
            Refusal::Full
        );
        let member = self
            .members
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("join the party first"))?;
        if sequence <= member.last_sequence {
            return Ok(());
        }
        ensure!(
            member
                .last_report_at
                .is_none_or(|last| now.saturating_sub(last) >= 50),
            "party reports too frequent"
        );
        member.last_sequence = sequence;
        member.last_seen = now;
        member.last_report_at = Some(now);
        // Out-of-order reports must not replace readiness for the active media.
        if report.generation == self.snapshot.generation && self.snapshot.selected_media().is_some()
        {
            member.report = report;
        }
        self.tick(now);
        Ok(())
    }

    pub fn local_report(&mut self, report: LocalReport, now: u64) -> Result<()> {
        validate_report(&report)?;
        // Reports from a previous load can still be queued while the host
        // chooses another episode. They keep the foreground heartbeat alive,
        // but cannot finish or change readiness for the current selection.
        let current = report.generation == self.snapshot.generation;
        let playing_current = current
            && report.loaded
            && report.seekable
            && !report.ended
            && self
                .snapshot
                .media
                .as_ref()
                .is_some_and(|media| media_matches(&media.identity, report.media.as_ref()));
        if playing_current
            && !self.snapshot.ended
            && let Some(media) = self.snapshot.media.as_mut()
            && report.duration.is_finite()
            && report.duration > 0.0
            && report.duration <= 604_800.0
            && !duration_matches(media.duration, report.duration)
        {
            // The host replaced its own stream with another edition of the
            // same episode. The host is the edition authority: adopt the new
            // duration so guests re-validate against it instead of the room
            // waiting forever on its own "different edition" host.
            media.duration = report.duration;
            let position = self
                .snapshot
                .timeline
                .position_at(now as f64)
                .min(report.duration);
            self.snapshot.timeline.position = position;
            self.snapshot.timeline.anchor_ms = now + START_LEAD_MS;
        }
        if playing_current
            && !self.held
            && !self.snapshot.timeline.paused
            && self.snapshot.timeline.anchor_ms <= now
        {
            let lag = self.snapshot.timeline.position_at(now as f64) - report.position;
            if (HOST_REANCHOR_MIN_S..=HOST_REANCHOR_MAX_S).contains(&lag) {
                self.snapshot.timeline.position = report.position;
                self.snapshot.timeline.anchor_ms = now;
            }
        }
        if current
            && report.ended
            && self
                .snapshot
                .media
                .as_ref()
                .is_some_and(|media| media_matches(&media.identity, report.media.as_ref()))
            && !self.snapshot.ended
        {
            self.reset_media(None, LocalReport::default(), now)?;
        }
        let host = self
            .members
            .get_mut(&self.snapshot.host_id)
            .expect("host exists");
        if report.generation == self.snapshot.generation && self.snapshot.selected_media().is_some()
        {
            host.report = report;
        }
        host.last_seen = now;
        self.tick(now);
        Ok(())
    }

    /// Publish the episode before the host has picked a playable asset.
    pub fn prepare_media(&mut self, mut media: PartyMedia, now: u64) -> Result<()> {
        ensure!(
            valid_identity(&media.identity),
            "invalid party media identity"
        );
        self.tick(now);
        ensure!(!self.snapshot.ended, Refusal::Ended);
        media.duration = 0.0;
        self.reset_media(None, LocalReport::default(), now)?;
        self.snapshot.pending_media = Some(media);
        self.tick(now);
        Ok(())
    }

    pub fn select_media(&mut self, media: PartyMedia, report: LocalReport, now: u64) -> Result<()> {
        self.select_media_for_generation(self.snapshot.generation, media, report, now)
    }

    pub fn select_media_for_generation(
        &mut self,
        generation: u64,
        media: PartyMedia,
        mut report: LocalReport,
        now: u64,
    ) -> Result<()> {
        self.tick(now);
        if generation != self.snapshot.generation {
            return Err(self.rejection(ControlRejectionReason::StaleGeneration));
        }
        validate_media(&media)?;
        validate_report(&report)?;
        ensure!(
            report.loaded && report.seekable && !report.ended,
            "load a seekable stream before hosting"
        );
        ensure!(
            duration_matches(media.duration, report.duration),
            "host media duration differs"
        );
        if report.media.is_none() {
            report.media = Some(media.identity.clone());
        }
        ensure!(
            media_matches(&media.identity, report.media.as_ref()),
            "host media differs"
        );
        self.tick(now);
        ensure!(!self.snapshot.ended, Refusal::Ended);
        if let Some(pending) = self.snapshot.pending_media.as_ref() {
            ensure!(
                media_matches(&pending.identity, Some(&media.identity)),
                "host selection changed"
            );
            // Keep the selection generation and guest sources they have
            // already resolved while the host was choosing its own stream.
            self.reset_media_generation(Some(media), report, now, false)
        } else {
            self.reset_media(Some(media), report, now)
        }
    }

    pub fn clear_media(&mut self, now: u64) -> Result<()> {
        self.tick(now);
        ensure!(!self.snapshot.ended, Refusal::Ended);
        self.reset_media(None, LocalReport::default(), now)
    }

    fn reset_media(
        &mut self,
        media: Option<PartyMedia>,
        report: LocalReport,
        now: u64,
    ) -> Result<()> {
        self.reset_media_generation(media, report, now, true)
    }

    fn reset_media_generation(
        &mut self,
        media: Option<PartyMedia>,
        mut report: LocalReport,
        now: u64,
        advance: bool,
    ) -> Result<()> {
        let generation = if advance {
            self.snapshot
                .generation
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("party generation exhausted"))?
        } else {
            self.snapshot.generation
        };
        report.generation = generation;
        self.snapshot.timeline = Timeline {
            position: report
                .position
                .min(media.as_ref().map_or(0.0, |media| media.duration)),
            anchor_ms: now + START_LEAD_MS,
            paused: media.is_none(),
            target_rate: self.snapshot.timeline.target_rate,
        };
        self.snapshot.media = media;
        self.snapshot.pending_media = None;
        self.snapshot.generation = generation;
        self.snapshot.error = None;
        self.intended_paused = false;
        self.held = false;
        // People already present chose to watch the next selection together:
        // hold its initial anchor while they resolve their own streams. New
        // arrivals during playback still join the barrier only once ready.
        // Transport sequence numbers and membership remain room-scoped.
        for member in self.members.values_mut() {
            if advance || member.report.generation != generation {
                member.report = LocalReport::default();
            }
            let waiting_for_selection = self.snapshot.media.is_some()
                && !member.participant.is_host
                && now.saturating_sub(member.last_seen) <= DISCONNECTED_MS;
            member.admitted = member.participant.is_host || waiting_for_selection;
            member.stalled = waiting_for_selection;
            member.bad_since = None;
            member.recovered_since = None;
            if member.participant.is_host {
                member.report = report.clone();
                member.last_seen = now;
            }
        }
        self.tick(now);
        Ok(())
    }

    /// Replace the invite capability; the old one keeps current members in.
    pub fn rotate_capability(&mut self, fresh: [u8; 32]) {
        let old = std::mem::replace(&mut self.capability, fresh);
        self.retired_capabilities.push(old);
    }

    pub fn remove(&mut self, id: &str, now: u64) -> Result<()> {
        ensure!(id != self.snapshot.host_id, "host must end the party");
        ensure!(self.members.remove(id).is_some(), "party member not found");
        self.revoked.insert(id.into());
        self.tick(now);
        Ok(())
    }

    pub fn command(&mut self, command: HostCommand, now: u64) -> Result<()> {
        self.tick(now);
        ensure!(!self.snapshot.ended, Refusal::Ended);
        if let Some(rate) = commanded_rate(command, self.snapshot.timeline.target_rate)? {
            let timeline = &mut self.snapshot.timeline;
            timeline.position = timeline.position_at(now as f64);
            // A scheduled start keeps its existing deadline. Active playback
            // continues from the position reached under the previous base rate.
            timeline.anchor_ms = timeline.anchor_ms.max(now);
            timeline.target_rate = rate;
            self.tick(now);
            return Ok(());
        }
        let duration = self
            .snapshot
            .media
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("choose party media first"))?
            .duration;
        let current = self.snapshot.timeline.position_at(now as f64);
        match command {
            HostCommand::SetPaused(paused) => {
                self.intended_paused = paused;
                self.snapshot.timeline = Timeline {
                    position: current,
                    anchor_ms: now + if paused { 0 } else { START_LEAD_MS },
                    paused: paused || self.held,
                    target_rate: self.snapshot.timeline.target_rate,
                };
            }
            HostCommand::SeekAbsolute(position) | HostCommand::SeekRelative(position) => {
                ensure!(
                    position.is_finite() && position.abs() <= 604_800.0,
                    "invalid seek"
                );
                let position = if matches!(command, HostCommand::SeekRelative(_)) {
                    current + position
                } else {
                    position
                };
                self.snapshot.timeline = Timeline {
                    position: position.clamp(0.0, duration),
                    anchor_ms: now + START_LEAD_MS,
                    paused: self.intended_paused || self.held,
                    target_rate: self.snapshot.timeline.target_rate,
                };
            }
            HostCommand::SetRate(_) | HostCommand::StepRate(_) | HostCommand::ResetRate => {
                unreachable!("rate commands handled before media validation");
            }
        }
        self.tick(now);
        Ok(())
    }

    fn rejection(&self, reason: ControlRejectionReason) -> anyhow::Error {
        ControlRejection {
            reason,
            snapshot: Box::new(self.snapshot.clone()),
        }
        .into()
    }

    pub fn set_control_policy(&mut self, policy: ControlPolicy, now: u64) -> Result<()> {
        self.tick(now);
        if self.snapshot.ended {
            return Err(self.rejection(ControlRejectionReason::Ended));
        }
        if self.snapshot.control_policy != policy {
            self.snapshot.control_revision = self
                .snapshot
                .control_revision
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("party control revision exhausted"))?;
            self.snapshot.control_policy = policy;
        }
        Ok(())
    }

    /// The transport supplies member identity; intents never carry an actor ID.
    /// Command bookkeeping cannot refresh heartbeat or consume report sequence.
    pub fn control(
        &mut self,
        id: &str,
        generation: u64,
        control_revision: u64,
        sequence: Option<u64>,
        intent: crate::wire::ControlIntent,
        now: u64,
    ) -> Result<()> {
        self.tick(now);
        if !self.members.contains_key(id) || self.revoked.contains(id) {
            return Err(self.rejection(ControlRejectionReason::PermissionDenied));
        }
        if let Some(sequence) = sequence {
            let member = self.members.get_mut(id).expect("member checked");
            if sequence == 0 || sequence <= member.last_control_sequence {
                return Err(self.rejection(ControlRejectionReason::Duplicate));
            }
            // Consume even rejected commands so replaying one after permissions
            // change cannot turn a rejected relative seek into an accepted one.
            member.last_control_sequence = sequence;
            let too_fast = member
                .last_control_at
                .is_some_and(|last| now.saturating_sub(last) < 50);
            member.last_control_at = Some(now);
            if too_fast {
                return Err(self.rejection(ControlRejectionReason::RateLimited));
            }
        }
        let reason = if self.snapshot.ended {
            Some(ControlRejectionReason::Ended)
        } else if generation != self.snapshot.generation {
            Some(ControlRejectionReason::StaleGeneration)
        } else if control_revision != self.snapshot.control_revision {
            Some(ControlRejectionReason::StaleControlRevision)
        } else if id != self.snapshot.host_id
            && self.snapshot.control_policy != ControlPolicy::Everyone
        {
            Some(ControlRejectionReason::PermissionDenied)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(self.rejection(reason));
        }
        match intent {
            crate::wire::ControlIntent::Playback(command) => {
                let rate = commanded_rate(command, self.snapshot.timeline.target_rate)
                    .map_err(|_| self.rejection(ControlRejectionReason::InvalidIntent))?;
                if self.snapshot.media.is_none() && rate.is_none() {
                    return Err(self.rejection(ControlRejectionReason::NoMedia));
                }
                if let HostCommand::SeekAbsolute(value) | HostCommand::SeekRelative(value) = command
                    && (!value.is_finite() || value.abs() > 604_800.0)
                {
                    return Err(self.rejection(ControlRejectionReason::InvalidIntent));
                }
                self.command(command, now)
            }
            crate::wire::ControlIntent::ProposeMedia(media) => {
                if !valid_identity(&media.identity) || media.duration != 0.0 {
                    return Err(self.rejection(ControlRejectionReason::InvalidIntent));
                }
                self.prepare_media(media, now)
            }
        }
    }

    pub fn continue_without_waiting(&mut self, now: u64) {
        if self.snapshot.media.is_none() || self.snapshot.ended {
            self.tick(now);
            return;
        }
        for member in self.members.values_mut() {
            if !member.participant.is_host
                && (!member.participant.ready || !member.participant.connected)
            {
                member.admitted = false;
            }
        }
        self.intended_paused = false;
        self.snapshot.timeline = Timeline {
            position: self.snapshot.timeline.position_at(now as f64),
            anchor_ms: now + START_LEAD_MS,
            paused: self.held,
            target_rate: self.snapshot.timeline.target_rate,
        };
        self.tick(now);
    }

    pub fn tick(&mut self, now: u64) {
        if self.expired(now) {
            self.snapshot.ended = true;
            self.snapshot.error = Some("party expired".into());
        }
        let mut waiting = Vec::new();
        for member in self.members.values_mut() {
            let age = now.saturating_sub(member.last_seen);
            // A slightly shorter compatible edition can reach EOF first, and a
            // guest whose own source failed (or whose profile cannot open the
            // title) cannot recover by waiting. Both remain visible, paused
            // members without holding everyone else; readiness re-admits them.
            if (member.report.ended || member.report.error.is_some())
                && !member.participant.is_host
                && member.report.generation == self.snapshot.generation
                && self.snapshot.media.as_ref().is_some_and(|media| {
                    media_matches(&media.identity, member.report.media.as_ref())
                })
            {
                member.admitted = false;
            }
            member.participant.connected = age <= DISCONNECTED_MS;
            member.participant.source_fingerprint = if !self.snapshot.ended
                && member.participant.connected
                && member.report.generation == self.snapshot.generation
                && !member.report.ended
                && member.report.error.is_none()
                && self.snapshot.media.as_ref().is_some_and(|media| {
                    media_matches(&media.identity, member.report.media.as_ref())
                }) {
                member.report.source_fingerprint
            } else {
                None
            };
            let mut issue = self.snapshot.media.as_ref().map_or_else(
                || Some("waiting for host to choose media".into()),
                |media| {
                    reason(
                        media,
                        self.snapshot.generation,
                        self.snapshot.timeline.target_rate,
                        &member.report,
                    )
                },
            );
            if !member.participant.connected {
                issue = Some("disconnected".into());
            }
            member.participant.ready = issue.is_none();
            member.participant.buffering = member.report.buffering;
            member.participant.position = member.report.position;
            member.participant.buffered_ahead = member.report.buffered_ahead;
            member.participant.reason = issue.clone();
            if issue.is_some() {
                member.recovered_since = None;
                let since = *member.bad_since.get_or_insert(now);
                if now.saturating_sub(since) >= STALL_DEBOUNCE_MS {
                    member.stalled = true;
                }
            } else {
                member.bad_since = None;
                let since = *member.recovered_since.get_or_insert(now);
                if !member.admitted || now.saturating_sub(since) >= RECOVER_MS {
                    member.admitted = true;
                    member.stalled = false;
                }
            }
            if !member.participant.is_host && age > DISCONNECT_GRACE_MS {
                member.admitted = false;
            }
            if !member.participant.is_host
                && !member.report.loaded
                && member
                    .bad_since
                    .is_some_and(|since| now.saturating_sub(since) >= UNLOADED_HOLD_MS)
            {
                member.admitted = false;
            }
            if self.snapshot.media.is_some()
                && member.admitted
                && member.stalled
                && (member.participant.is_host || self.snapshot.wait_for_guests)
            {
                waiting.push(member.participant.name.clone());
            }
        }
        let hold = !waiting.is_empty();
        if hold != self.held {
            let position = self.snapshot.timeline.position_at(now as f64);
            self.snapshot.timeline = Timeline {
                position,
                anchor_ms: now + START_LEAD_MS,
                paused: hold || self.intended_paused,
                target_rate: self.snapshot.timeline.target_rate,
            };
            self.held = hold;
        }
        if self.snapshot.ended || self.snapshot.media.is_none() {
            self.snapshot.timeline.paused = true;
        }
        self.snapshot.waiting = waiting;
        self.snapshot.participants = self
            .members
            .values()
            .filter(|member| !Self::dormant(member, now))
            .map(|m| m.participant.clone())
            .collect();
        self.snapshot.revision = self.snapshot.revision.saturating_add(1);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn media() -> PartyMedia {
        PartyMedia {
            identity: MediaIdentity {
                media_type: "movie".into(),
                title_id: "tt123".into(),
                title: "Example".into(),
                ..MediaIdentity::default()
            },
            season: None,
            episode: None,
            duration: 120.0,
        }
    }

    pub(crate) fn report() -> LocalReport {
        LocalReport {
            generation: 1,
            media: Some(media().identity),
            loaded: true,
            seekable: true,
            position: 10.0,
            duration: 120.0,
            buffered_ahead: 20.0,
            ready: true,
            ..LocalReport::default()
        }
    }

    pub(crate) fn room() -> HostRoom {
        HostRoom::new(
            "a".repeat(32),
            "host".into(),
            [7; 32],
            media(),
            report(),
            "Host".into(),
            0,
        )
    }

    fn rejected(result: Result<()>, expected: ControlRejectionReason) {
        let error = result.unwrap_err();
        assert_eq!(
            error.downcast_ref::<ControlRejection>().unwrap().reason,
            expected
        );
    }

    #[test]
    fn unified_policy_is_live_and_old_permission_revisions_never_revive() {
        use crate::wire::ControlIntent;
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 10).unwrap();
        assert_eq!(room.snapshot.control_policy, ControlPolicy::HostOnly);
        for (sequence, intent) in [
            ControlIntent::Playback(HostCommand::SetPaused(true)),
            ControlIntent::Playback(HostCommand::SeekAbsolute(50.0)),
            ControlIntent::ProposeMedia(PartyMedia {
                duration: 0.0,
                ..media()
            }),
        ]
        .into_iter()
        .enumerate()
        {
            rejected(
                room.control(
                    "guest",
                    1,
                    0,
                    Some(sequence as u64 + 1),
                    intent,
                    100 + sequence as u64 * 100,
                ),
                ControlRejectionReason::PermissionDenied,
            );
        }
        room.set_control_policy(ControlPolicy::Everyone, 400)
            .unwrap();
        let revision = room.snapshot.control_revision;
        room.control(
            "guest",
            1,
            revision,
            Some(4),
            ControlIntent::Playback(HostCommand::SetPaused(true)),
            500,
        )
        .unwrap();
        assert!(room.snapshot.timeline.paused);
        room.control(
            "guest",
            1,
            revision,
            Some(5),
            ControlIntent::Playback(HostCommand::SeekAbsolute(50.0)),
            600,
        )
        .unwrap();
        assert_eq!(room.snapshot.timeline.position, 50.0);
        room.set_control_policy(ControlPolicy::HostOnly, 700)
            .unwrap();
        room.set_control_policy(ControlPolicy::Everyone, 800)
            .unwrap();
        rejected(
            room.control(
                "guest",
                1,
                revision,
                Some(6),
                ControlIntent::Playback(HostCommand::SeekRelative(10.0)),
                900,
            ),
            ControlRejectionReason::StaleControlRevision,
        );
        assert_eq!(room.snapshot.timeline.position, 50.0);
        let current_revision = room.snapshot.control_revision;
        room.tick(950);
        room.set_control_policy(ControlPolicy::Everyone, 960)
            .unwrap();
        assert_eq!(room.snapshot.control_revision, current_revision);
    }

    #[test]
    fn commands_are_replay_safe_bounded_and_do_not_starve_reports_or_heartbeat() {
        use crate::wire::ControlIntent;
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 10).unwrap();
        room.set_control_policy(ControlPolicy::Everyone, 20)
            .unwrap();
        let revision = room.snapshot.control_revision;
        let seek = ControlIntent::Playback(HostCommand::SeekRelative(10.0));
        room.control("guest", 1, revision, Some(1), seek.clone(), 100)
            .unwrap();
        assert_eq!(room.snapshot.timeline.position, 20.0);
        rejected(
            room.control("guest", 1, revision, Some(1), seek.clone(), 200),
            ControlRejectionReason::Duplicate,
        );
        assert_eq!(room.snapshot.timeline.position, 20.0);
        room.report("guest", report(), 2, 200).unwrap();
        room.control("guest", 1, revision, Some(2), seek.clone(), 201)
            .unwrap();
        rejected(
            room.control("guest", 1, revision, Some(3), seek.clone(), 202),
            ControlRejectionReason::RateLimited,
        );
        // Command sequence numbers, even arbitrarily large ones, cannot
        // invalidate the next report or consume its independent rate budget.
        room.control("guest", 1, revision, Some(999), seek.clone(), 300)
            .unwrap();
        room.report("guest", report(), 3, 300).unwrap();
        for (index, value) in [f64::NAN, f64::INFINITY, -f64::INFINITY, 604_801.0]
            .into_iter()
            .enumerate()
        {
            rejected(
                room.control(
                    "guest",
                    1,
                    revision,
                    Some(1000 + index as u64),
                    ControlIntent::Playback(HostCommand::SeekAbsolute(value)),
                    400 + index as u64 * 100,
                ),
                ControlRejectionReason::InvalidIntent,
            );
        }
        room.control("guest", 1, revision, Some(2000), seek, 5_000)
            .unwrap();
        assert!(
            !room.members["guest"].participant.connected,
            "controls cannot fake readiness heartbeats"
        );
        room.report("guest", report(), 4, 5_000).unwrap();
        assert!(room.members["guest"].participant.connected);
    }

    #[test]
    fn media_proposals_are_first_wins_and_activation_has_an_aba_guard() {
        use crate::wire::ControlIntent;
        let mut room = room();
        room.join("a", "Alice".into(), 1, 10).unwrap();
        room.join("b", "Bob".into(), 1, 10).unwrap();
        room.set_control_policy(ControlPolicy::Everyone, 20)
            .unwrap();
        let revision = room.snapshot.control_revision;
        let proposal = PartyMedia {
            duration: 0.0,
            ..media()
        };
        room.control(
            "a",
            1,
            revision,
            Some(1),
            ControlIntent::ProposeMedia(proposal.clone()),
            100,
        )
        .unwrap();
        let accepted = room.snapshot.generation;
        rejected(
            room.control(
                "b",
                1,
                revision,
                Some(1),
                ControlIntent::ProposeMedia(proposal.clone()),
                100,
            ),
            ControlRejectionReason::StaleGeneration,
        );
        assert_eq!(room.snapshot.generation, accepted);
        assert!(room.snapshot.media.is_none());
        assert_eq!(room.snapshot.pending_media.as_ref().unwrap().duration, 0.0);
        let ready = LocalReport {
            generation: accepted,
            ..report()
        };
        room.report("a", ready.clone(), 2, 200).unwrap();
        room.select_media_for_generation(accepted, media(), ready, 300)
            .unwrap();
        assert_eq!(room.snapshot.generation, accepted);
        assert!(room.members["a"].participant.ready);
        let mut other = proposal.clone();
        other.identity.episode_id = "other".into();
        room.control(
            "b",
            accepted,
            revision,
            Some(2),
            ControlIntent::ProposeMedia(other),
            400,
        )
        .unwrap();
        let other_generation = room.snapshot.generation;
        room.control(
            "a",
            other_generation,
            revision,
            Some(2),
            ControlIntent::ProposeMedia(proposal),
            500,
        )
        .unwrap();
        let latest_generation = room.snapshot.generation;
        rejected(
            room.select_media_for_generation(accepted, media(), report(), 600),
            ControlRejectionReason::StaleGeneration,
        );
        assert_eq!(room.snapshot.generation, latest_generation);
        assert!(room.snapshot.media.is_none());
        room.select_media_for_generation(latest_generation, media(), report(), 700)
            .unwrap();
        assert_eq!(room.snapshot.generation, latest_generation);
    }

    #[test]
    fn timeline_is_host_led_scheduled_and_relative_seeks_use_anchor() {
        let mut room = room();
        assert_eq!(room.snapshot.timeline.position_at(500.0), 10.0);
        assert_eq!(room.snapshot.timeline.position_at(2_000.0), 11.0);
        room.command(HostCommand::SeekRelative(20.0), 2_000)
            .unwrap();
        assert_eq!(room.snapshot.timeline.position, 31.0);
        assert_eq!(room.snapshot.timeline.anchor_ms, 3_000);
        room.command(HostCommand::SetPaused(true), 4_000).unwrap();
        assert_eq!(room.snapshot.timeline.position_at(9_000.0), 32.0);
        assert!(
            room.command(HostCommand::SeekAbsolute(f64::NAN), 4_000)
                .is_err()
        );
    }

    #[test]
    fn capability_expiry_membership_and_queued_revocation() {
        let mut room = room();
        assert!(
            room.authorize(&"a".repeat(32), &[8; 32], "guest", 1)
                .is_err()
        );
        assert!(
            room.authorize(&"b".repeat(32), &[7; 32], "guest", 1)
                .is_err()
        );
        room.authorize(&"a".repeat(32), &[7; 32], "guest", 1)
            .unwrap();
        room.join("guest", "Guest".into(), 1, 1).unwrap();
        room.remove("guest", 2).unwrap();
        assert!(
            room.authorize(&"a".repeat(32), &[7; 32], "guest", 3)
                .is_err()
        );
        assert!(
            room.join("new", "New".into(), 1, INVITE_LIFETIME_MS + 1)
                .is_err()
        );
        assert!(
            room.authorize(&"a".repeat(32), &[7; 32], "new", ROOM_IDLE_MS)
                .is_err()
        );
    }

    #[test]
    fn a_kick_re_keys_the_invite_without_dropping_other_members() {
        let mut room = room();
        let id = "a".repeat(32);
        room.join("stays", "Stays".into(), 1, 1).unwrap();
        room.join("kicked", "Kicked".into(), 1, 1).unwrap();
        room.remove("kicked", 2).unwrap();
        room.rotate_capability([9; 32]);
        // Remaining members keep using the capability they joined with.
        room.authorize(&id, &[7; 32], "stays", 3).unwrap();
        // The kicked guest's invite cannot admit it under a new endpoint id.
        assert!(room.authorize(&id, &[7; 32], "kicked-again", 3).is_err());
        // A freshly issued invite still admits newcomers.
        room.authorize(&id, &[9; 32], "newcomer", 3).unwrap();
    }

    #[test]
    fn unready_guests_do_not_stall_and_wrong_edition_never_admits() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.local_report(report(), 1_000).unwrap();
        assert!(room.snapshot.waiting.is_empty());
        let mut wrong = report();
        wrong.duration = 130.0;
        room.report("guest", wrong, 2, 1_100).unwrap();
        assert!(
            !room
                .snapshot
                .participants
                .iter()
                .find(|p| p.id == "guest")
                .unwrap()
                .ready
        );
        assert!(!room.members["guest"].admitted);
        let mut wrong = report();
        wrong.media.as_mut().unwrap().title_id = "different".into();
        room.report("guest", wrong, 3, 1_200).unwrap();
        assert!(!room.members["guest"].admitted);
        room.report("guest", report(), 4, 1_300).unwrap();
        assert!(room.members["guest"].admitted);
    }

    #[test]
    fn buffering_debounce_recovery_and_disconnect_grace_are_finite() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.report("guest", report(), 2, 200).unwrap();
        let mut stalled = report();
        stalled.buffering = true;
        room.report("guest", stalled.clone(), 3, 300).unwrap();
        assert!(!room.snapshot.timeline.paused);
        room.report("guest", stalled, 4, 1_100).unwrap();
        assert!(room.snapshot.timeline.paused);
        room.command(HostCommand::SetPaused(false), 1_100).unwrap();
        assert!(
            room.snapshot.timeline.paused,
            "manual resume cannot bypass wait policy"
        );
        room.report("guest", report(), 5, 1_200).unwrap();
        assert!(room.snapshot.timeline.paused);
        room.report("guest", report(), 6, 1_700).unwrap();
        assert!(!room.snapshot.timeline.paused);
        assert_eq!(room.snapshot.timeline.anchor_ms, 2_700);
        room.local_report(report(), 4_000).unwrap();
        assert!(
            !room.snapshot.timeline.paused,
            "one slow heartbeat is not a disconnect"
        );
        room.local_report(report(), 6_000).unwrap();
        room.local_report(report(), 7_000).unwrap();
        assert!(room.snapshot.timeline.paused);
        room.local_report(report(), 12_000).unwrap();
        assert!(
            !room.snapshot.timeline.paused,
            "disconnected guests cannot hold forever"
        );
        assert!(!room.members["guest"].admitted);
    }

    #[test]
    fn stale_generations_duplicates_and_left_members_cannot_mutate() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.report("guest", report(), 2, 200).unwrap();
        let mut stale = report();
        stale.generation = 0;
        stale.position = 99.0;
        room.report("guest", stale, 3, 300).unwrap();
        assert_eq!(room.members["guest"].report.position, 10.0);
        let mut duplicated = report();
        duplicated.position = 77.0;
        room.report("guest", duplicated, 2, 400).unwrap();
        assert_eq!(room.members["guest"].report.position, 10.0);
        room.remove("guest", 500).unwrap();
        assert!(room.report("guest", report(), 9, 600).is_err());
    }

    #[test]
    fn member_limit_and_unselected_host_playback_do_not_replace_shared_media() {
        let mut room = room();
        for n in 1..MAX_MEMBERS {
            room.join(&format!("g{n}"), "Guest".into(), 1, n as u64)
                .unwrap();
        }
        assert!(room.join("extra", "Extra".into(), 1, 50).is_err());
        let mut changed = report();
        changed.media.as_mut().unwrap().episode_id = "next".into();
        room.local_report(changed, 100).unwrap();
        assert!(!room.snapshot.ended);
        assert_eq!(room.snapshot.media, Some(media()));
        assert!(!room.members["host"].participant.ready);
    }

    #[test]
    fn host_silence_holds_the_room_and_the_returning_host_resumes_it() {
        // A suspended Android host stops reporting. Nobody may end the room
        // for that: guests see the host as away and the shared clock holds.
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.report("guest", report(), 2, 200).unwrap();
        room.local_report(report(), 1_200).unwrap();
        assert!(!room.snapshot.timeline.paused);
        let away = 1_200 + HOST_TIMEOUT_MS + 5_000;
        room.report("guest", report(), 3, away).unwrap();
        assert!(!room.snapshot.ended);
        room.report("guest", report(), 4, away + STALL_DEBOUNCE_MS)
            .unwrap();
        assert!(!room.snapshot.ended);
        assert_eq!(room.snapshot.waiting, ["Host"]);
        assert!(room.snapshot.timeline.paused);
        let host = room
            .snapshot
            .participants
            .iter()
            .find(|p| p.is_host)
            .unwrap();
        assert!(!host.connected && !host.ready);
        assert_eq!(host.reason.as_deref(), Some("disconnected"));
        // The host's own first report after resume never ends the room either.
        room.local_report(report(), away + 100).unwrap();
        assert!(!room.snapshot.ended);
        assert!(room.snapshot.error.is_none());
        room.local_report(report(), away + 100 + RECOVER_MS)
            .unwrap();
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.timeline.paused);
        room.command(HostCommand::SetPaused(false), away + 700)
            .unwrap();
        assert!(!room.snapshot.ended);
    }

    #[test]
    fn rooms_expire_on_host_silence_or_the_absolute_cap_only() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.local_report(report(), 10_000).unwrap();
        // Guests alone cannot keep a room alive forever without its host.
        room.report("guest", report(), 2, 10_000 + ROOM_IDLE_MS - 1_000)
            .unwrap();
        assert!(!room.snapshot.ended);
        room.report("guest", report(), 3, 10_000 + ROOM_IDLE_MS)
            .unwrap();
        assert!(room.snapshot.ended);
        assert_eq!(room.snapshot.error.as_deref(), Some("party expired"));

        let mut marathon = super::tests::room();
        let mut now = 0;
        while now + ROOM_IDLE_MS / 2 < ROOM_MAX_LIFETIME_MS {
            now += ROOM_IDLE_MS / 2;
            marathon.local_report(report(), now).unwrap();
            assert!(!marathon.snapshot.ended, "active hosts slide the lifetime");
        }
        marathon
            .local_report(report(), ROOM_MAX_LIFETIME_MS)
            .unwrap();
        assert!(marathon.snapshot.ended);
    }

    #[test]
    fn host_edition_replacement_adopts_its_duration_instead_of_waiting_on_itself() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.report("guest", report(), 2, 200).unwrap();
        room.local_report(report(), 1_200).unwrap();
        let mut other_cut = report();
        other_cut.duration = 130.0;
        other_cut.position = 10.0;
        room.local_report(other_cut, 2_000).unwrap();
        assert_eq!(room.snapshot.media.as_ref().unwrap().duration, 130.0);
        assert!(room.members["host"].participant.ready);
        assert_eq!(room.snapshot.timeline.anchor_ms, 2_000 + START_LEAD_MS);
        // Guests now validate against the host's edition: the 120 s guest is
        // the one shown as a different edition, and it holds like any other
        // present member until the host continues or it picks another source.
        room.report("guest", report(), 3, 2_100).unwrap();
        let guest = room
            .snapshot
            .participants
            .iter()
            .find(|p| !p.is_host)
            .unwrap();
        assert_eq!(
            guest.reason.as_deref(),
            Some("different media duration or edition")
        );
        assert_eq!(room.snapshot.generation, 1, "same selection, no re-follow");
        // A still-loading report (no duration yet) must not shrink the media.
        let mut loading = report();
        loading.duration = 0.0;
        loading.loaded = false;
        room.local_report(loading, 2_200).unwrap();
        assert_eq!(room.snapshot.media.as_ref().unwrap().duration, 130.0);
    }

    #[test]
    fn host_micro_stalls_reanchor_the_clock_only_inside_the_window() {
        let mut room = room();
        room.local_report(report(), 1_000).unwrap();
        // Position 10 at anchor 1_000: at 3_000 the clock says 12. A host
        // report at 11 (one second behind, under the stall debounce) pulls
        // the clock back rather than making the host skip ahead.
        let mut behind = report();
        behind.position = 11.0;
        room.local_report(behind, 3_000).unwrap();
        assert_eq!(room.snapshot.timeline.position, 11.0);
        assert_eq!(room.snapshot.timeline.anchor_ms, 3_000);
        // Small jitter and the host running ahead leave the clock alone.
        let mut jitter = report();
        jitter.position = 12.6;
        room.local_report(jitter, 5_000).unwrap();
        assert_eq!(room.snapshot.timeline.anchor_ms, 3_000);
        let mut ahead = report();
        ahead.position = 20.0;
        room.local_report(ahead, 6_000).unwrap();
        assert_eq!(room.snapshot.timeline.anchor_ms, 3_000);
        // A large gap is a real stall or seek: drift correction handles it.
        let mut far = report();
        far.position = 5.0;
        room.local_report(far, 7_000).unwrap();
        assert_eq!(room.snapshot.timeline.anchor_ms, 3_000);
        // Paused or scheduled timelines never move.
        room.command(HostCommand::SetPaused(true), 7_100).unwrap();
        let paused_position = room.snapshot.timeline.position;
        let mut lagging = report();
        lagging.position = paused_position - 1.0;
        room.local_report(lagging, 7_200).unwrap();
        assert_eq!(room.snapshot.timeline.position, paused_position);
    }

    #[test]
    fn dormant_members_free_their_seat_and_return_only_while_room_has_space() {
        let mut room = room();
        room.join("ghost", "Ghost".into(), 1, 100).unwrap();
        room.report("ghost", report(), 2, 200).unwrap();
        for n in 1..MAX_MEMBERS - 1 {
            room.join(&format!("g{n}"), "Guest".into(), 1, 300 + n as u64)
                .unwrap();
        }
        assert!(room.join("extra", "Extra".into(), 1, 400).is_err());
        let later = 200 + DORMANT_MS + 1;
        room.local_report(report(), later).unwrap();
        assert!(
            room.snapshot.participants.iter().all(|p| p.id != "ghost"),
            "a long-gone member no longer clutters the People list"
        );
        assert_eq!(room.snapshot.participants.len(), MAX_MEMBERS - 1);
        room.join("extra", "Extra".into(), 1, later + 1).unwrap();
        assert_eq!(room.snapshot.participants.len(), MAX_MEMBERS);
        // The ghost's identity still exists; it is not revoked, but the room
        // is full now so it stays hidden until a seat frees up.
        let full = room.report("ghost", report(), 3, later + 2).unwrap_err();
        assert_eq!(full.to_string(), "party is full");
        assert_eq!(Refusal::of(&full), Some(Refusal::Full));
        assert!(room.snapshot.participants.iter().all(|p| p.id != "ghost"));
        room.remove("extra", later + 3).unwrap();
        room.report("ghost", report(), 3, later + 4).unwrap();
        assert!(room.snapshot.participants.iter().any(|p| p.id == "ghost"));
    }

    #[test]
    fn invite_renewal_extends_joining_without_changing_the_room() {
        let mut room = room();
        assert!(
            room.join("late", "Late".into(), 1, INVITE_LIFETIME_MS + 1)
                .is_err()
        );
        room.local_report(report(), INVITE_LIFETIME_MS - 1_000)
            .unwrap();
        room.renew_invite(INVITE_LIFETIME_MS - 1_000).unwrap();
        room.join("late", "Late".into(), 1, INVITE_LIFETIME_MS + 1)
            .unwrap();
        assert_eq!(room.snapshot.room_id, "a".repeat(32));
        assert_eq!(room.capability, [7; 32]);
        assert!(
            room.join("later", "Later".into(), 1, 2 * INVITE_LIFETIME_MS)
                .is_err()
        );
        room.end("party has ended", 2 * INVITE_LIFETIME_MS);
        assert!(room.renew_invite(2 * INVITE_LIFETIME_MS).is_err());
    }

    #[test]
    fn failed_guest_sources_do_not_hold_the_room() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.report("guest", report(), 2, 200).unwrap();
        let mut broken = report();
        broken.error = Some("local source unavailable".into());
        broken.ready = false;
        room.report("guest", broken.clone(), 3, 300).unwrap();
        room.local_report(report(), 1_300).unwrap();
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.timeline.paused);
        let guest = room
            .snapshot
            .participants
            .iter()
            .find(|p| !p.is_host)
            .unwrap();
        assert_eq!(guest.reason.as_deref(), Some("local source unavailable"));
        room.report("guest", report(), 4, 1_400).unwrap();
        assert!(room.members["guest"].admitted);
    }

    #[test]
    fn ended_rooms_answer_members_with_the_ended_snapshot() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.end("party has ended", 200);
        assert!(room.snapshot.ended && room.snapshot.timeline.paused);
        room.authorize(&"a".repeat(32), &[7; 32], "guest", 300)
            .unwrap();
        room.report("guest", report(), 2, 300).unwrap();
        assert!(room.snapshot.ended);
        assert_eq!(room.snapshot.error.as_deref(), Some("party has ended"));
        assert!(room.command(HostCommand::SetPaused(false), 400).is_err());
        assert!(
            room.authorize(&"a".repeat(32), &[7; 32], "stranger", 300)
                .is_err()
        );
    }

    #[test]
    fn eof_parked_guests_seek_back_for_a_host_rewind() {
        let mut snapshot = room().snapshot;
        snapshot.timeline = Timeline {
            position: 30.0,
            anchor_ms: 0,
            paused: false,
            target_rate: 1.0,
        };
        let eof = LocalReport {
            ended: true,
            position: 120.0,
            buffered_ahead: 0.0,
            ..report()
        };
        let correction = drift_correction(&snapshot, &eof, 1_000);
        assert!(correction.paused, "not ready until the seek clears EOF");
        assert_eq!(correction.seek_to, Some(31.0));
        // Near the end the player stays parked: that is where it belongs.
        snapshot.timeline.position = 117.0;
        let correction = drift_correction(&snapshot, &eof, 1_000);
        assert_eq!(correction.seek_to, None);
    }

    #[test]
    fn guest_eof_does_not_hold_room_and_host_eof_returns_to_lobby() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.report("guest", report(), 2, 200).unwrap();
        let eof = LocalReport {
            ended: true,
            position: 120.0,
            buffered_ahead: 0.0,
            ..report()
        };
        room.report("guest", eof.clone(), 3, 300).unwrap();
        room.local_report(report(), 1_200).unwrap();
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.ended);
        assert!(!room.members["guest"].admitted);
        assert!(!room.members["guest"].participant.ready);
        let correction = drift_correction(&room.snapshot, &eof, 1_200);
        // Parked at EOF far ahead of the room, the guest follows the host back.
        assert!(correction.paused && correction.seek_to.is_some());
        room.report("guest", report(), 4, 1_300).unwrap();
        assert!(room.members["guest"].admitted);
        room.local_report(eof, 1_400).unwrap();
        assert!(!room.snapshot.ended && room.snapshot.timeline.paused);
        assert!(room.snapshot.media.is_none());
        assert_eq!(room.snapshot.timeline.position, 0.0);
        assert_eq!(room.snapshot.generation, 2);
        assert_eq!(room.members.len(), 2);
        assert!(room.snapshot.error.is_none());
        // A final duplicate decoder event cannot end the lobby or next episode.
        room.local_report(
            LocalReport {
                ended: true,
                ..report()
            },
            1_500,
        )
        .unwrap();
        assert!(!room.snapshot.ended && room.snapshot.media.is_none());
        room.select_media(media(), report(), 1_600).unwrap();
        assert_eq!(room.snapshot.generation, 3);
        assert!(!room.snapshot.ended);
    }

    #[test]
    fn lobby_join_and_media_replacement_keep_room_membership_and_expiry() {
        let mut room = HostRoom::lobby("a".repeat(32), "host".into(), [7; 32], "Host".into(), 0);
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.local_report(LocalReport::default(), 1_000).unwrap();
        assert!(room.snapshot.media.is_none());
        assert!(room.snapshot.waiting.is_empty());
        assert!(room.snapshot.timeline.paused && !room.snapshot.ended);
        assert!(
            room.command(HostCommand::SeekAbsolute(10.0), 1_000)
                .is_err()
        );
        let correction = drift_correction(&room.snapshot, &report(), 1_000);
        assert!(correction.paused && correction.seek_to.is_none() && correction.rate == 1.0);
        room.select_media(media(), report(), 1_100).unwrap();
        assert_eq!(room.snapshot.generation, 2);
        assert!(room.members["host"].participant.ready);
        let mut ready = report();
        ready.generation = 2;
        room.report("guest", ready, 2, 1_200).unwrap();
        assert!(room.members["guest"].admitted);
        room.clear_media(1_300).unwrap();
        assert_eq!(room.snapshot.generation, 3);
        assert!(room.snapshot.media.is_none() && room.snapshot.waiting.is_empty());
        assert!(!room.members["guest"].admitted);
        let mut next = media();
        next.identity.episode_id = "episode-2".into();
        let next_report = LocalReport {
            media: Some(next.identity.clone()),
            position: 0.0,
            ..report()
        };
        room.select_media(next.clone(), next_report, 1_400).unwrap();
        assert_eq!(room.snapshot.media, Some(next));
        assert_eq!(room.snapshot.generation, 4);
        assert_eq!(room.snapshot.room_id, "a".repeat(32));
        assert_eq!(room.capability, [7; 32]);
        assert_eq!(room.created, 0);
        assert_eq!(room.members.len(), 2);
        assert_eq!(room.members["guest"].last_sequence, 2);
        assert!(room.members["guest"].admitted);
        assert_eq!(room.snapshot.waiting, ["Guest"]);
        assert!(room.snapshot.timeline.paused);
        assert!(!room.members["guest"].participant.ready);
        let stale = LocalReport {
            ended: true,
            position: 120.0,
            ..report()
        };
        room.report("guest", stale.clone(), 3, 1_500).unwrap();
        room.local_report(stale, 1_500).unwrap();
        assert!(!room.snapshot.ended);
        assert_eq!(room.snapshot.timeline.position, 0.0);
        assert!(room.members["host"].participant.ready);
        assert!(!room.members["guest"].participant.ready);
        assert!(
            room.join("late", "Late".into(), 1, INVITE_LIFETIME_MS + 1)
                .is_err()
        );
        assert!(room.clear_media(ROOM_IDLE_MS + 1_500).is_err());
        assert!(room.snapshot.ended);
    }

    #[test]
    fn lobby_members_hold_the_initial_anchor_and_replacements_until_ready() {
        let mut room = HostRoom::lobby("a".repeat(32), "host".into(), [7; 32], "Host".into(), 0);
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.select_media(media(), report(), 200).unwrap();
        assert!(room.snapshot.timeline.paused);
        assert_eq!(room.snapshot.timeline.position_at(5_000.0), 10.0);
        assert_eq!(room.snapshot.waiting, ["Guest"]);
        let ready = LocalReport {
            generation: room.snapshot.generation,
            ..report()
        };
        room.report("guest", ready.clone(), 2, 300).unwrap();
        assert!(
            room.snapshot.timeline.paused,
            "readiness must settle before resuming"
        );
        room.report("guest", ready.clone(), 3, 800).unwrap();
        assert!(!room.snapshot.timeline.paused);
        assert_eq!(room.snapshot.timeline.anchor_ms, 1_800);
        room.select_media(media(), report(), 900).unwrap();
        assert_eq!(room.snapshot.waiting, ["Guest"]);
        assert!(room.snapshot.timeline.paused);
        // Even the same episode must report readiness for its new generation.
        room.report("guest", ready, 4, 1_000).unwrap();
        assert!(room.snapshot.timeline.paused);
        // The old decoder may still expose EOF while the app is waiting for
        // this generation's matching source; that is not this episode's EOF.
        room.report(
            "guest",
            LocalReport {
                generation: room.snapshot.generation,
                ended: true,
                ..LocalReport::default()
            },
            5,
            1_100,
        )
        .unwrap();
        assert!(room.snapshot.timeline.paused);
        let ready = LocalReport {
            generation: room.snapshot.generation,
            ..report()
        };
        room.report("guest", ready.clone(), 6, 1_200).unwrap();
        room.report("guest", ready, 7, 1_700).unwrap();
        assert!(!room.snapshot.timeline.paused);
        // A new arrival must choose a source before it can stall this playback.
        room.join("late", "Late".into(), 1, 1_800).unwrap();
        room.local_report(
            LocalReport {
                generation: room.snapshot.generation,
                ..report()
            },
            2_600,
        )
        .unwrap();
        assert!(!room.members["late"].admitted);
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.timeline.paused);
    }

    #[test]
    fn initial_selection_wait_can_be_disabled_or_skipped_by_host() {
        for disable_wait in [false, true] {
            let mut room = room();
            room.join("guest", "Guest".into(), 1, 100).unwrap();
            room.select_media(media(), report(), 200).unwrap();
            assert!(room.snapshot.timeline.paused);
            if disable_wait {
                room.snapshot.wait_for_guests = false;
                room.tick(300);
            } else {
                room.continue_without_waiting(300);
                assert!(!room.members["guest"].admitted);
            }
            assert!(room.snapshot.waiting.is_empty());
            assert!(!room.snapshot.timeline.paused);
            assert_eq!(room.snapshot.timeline.anchor_ms, 1_300);
            room.clear_media(400).unwrap();
            assert!(room.snapshot.waiting.is_empty());
            assert!(room.snapshot.timeline.paused);
        }
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.snapshot.wait_for_guests = false;
        room.select_media(media(), report(), 200).unwrap();
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.timeline.paused);
    }

    #[test]
    fn initial_selection_wait_has_finite_disconnect_grace() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.select_media(media(), report(), 200).unwrap();
        let current = LocalReport {
            generation: room.snapshot.generation,
            ..report()
        };
        room.local_report(current.clone(), 5_000).unwrap();
        assert!(!room.members["guest"].participant.connected);
        assert!(room.snapshot.timeline.paused);
        assert_eq!(room.snapshot.waiting, ["Guest"]);
        room.local_report(current, 10_101).unwrap();
        assert!(!room.members["guest"].admitted);
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.timeline.paused);
        assert!(!room.snapshot.ended);
        // A member already disconnected when selection changes is not waited on.
        room.select_media(media(), report(), 10_200).unwrap();
        assert!(!room.members["guest"].admitted);
        assert!(room.snapshot.waiting.is_empty());
        assert!(!room.snapshot.timeline.paused);
    }

    #[test]
    fn clearing_media_preserves_revocation_and_does_not_revive_ended_rooms() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        room.remove("guest", 200).unwrap();
        room.clear_media(300).unwrap();
        room.select_media(media(), report(), 400).unwrap();
        assert!(
            room.authorize(&"a".repeat(32), &[7; 32], "guest", 500)
                .is_err()
        );
        assert!(
            room.select_media(media(), report(), ROOM_IDLE_MS + 401)
                .is_err()
        );
        assert!(room.snapshot.ended);
    }

    #[test]
    fn paused_alignment_clock_offset_and_drift_never_change_preferences() {
        let mut snapshot = room().snapshot;
        snapshot.clock_offset_ms = 5_000.0;
        snapshot.timeline = Timeline {
            position: 40.0,
            anchor_ms: 6_000,
            paused: false,
            target_rate: 1.0,
        };
        let local = report();
        let correction = drift_correction(&snapshot, &local, 500);
        assert!(correction.paused);
        assert_eq!(correction.seek_to, Some(40.0));
        let near = LocalReport {
            position: 39.3,
            ..report()
        };
        assert_eq!(drift_correction(&snapshot, &near, 500).seek_to, Some(40.0));
        let empty = LocalReport {
            position: 39.3,
            buffered_ahead: 0.0,
            ..report()
        };
        let correction = drift_correction(&snapshot, &empty, 2_000);
        assert!(correction.paused);
        assert_eq!(correction.seek_to, Some(41.0));
        let local = LocalReport {
            position: 40.4,
            ..report()
        };
        let correction = drift_correction(&snapshot, &local, 2_000);
        assert!(!correction.paused);
        assert_eq!(correction.rate, 1.03);
        assert_eq!(correction.seek_to, None);
        let local = LocalReport {
            position: 41.1,
            ..report()
        };
        assert_eq!(drift_correction(&snapshot, &local, 2_000).rate, 1.0);
        snapshot.connected = false;
        assert!(drift_correction(&snapshot, &local, 2_000).paused);
    }
}

#[cfg(test)]
mod source_hint_tests {
    use super::tests::{media, report, room};
    use super::*;

    #[test]
    fn source_hints_are_scoped_to_current_media_generation_and_connection() {
        let mut room = room();
        let mut host = report();
        host.source_fingerprint = Some([1; 32]);
        room.local_report(host, 100).unwrap();
        room.join("guest", "Guest".into(), 1, 100).unwrap();
        let mut guest = report();
        guest.source_fingerprint = Some([2; 32]);
        room.report("guest", guest.clone(), 2, 200).unwrap();
        let hints = |room: &HostRoom| {
            room.snapshot
                .participants
                .iter()
                .map(|p| (p.id.clone(), p.source_fingerprint))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(hints(&room)["host"], Some([1; 32]));
        assert_eq!(hints(&room)["guest"], Some([2; 32]));

        guest.media.as_mut().unwrap().episode_id = "wrong-episode".into();
        room.report("guest", guest.clone(), 3, 300).unwrap();
        assert_eq!(hints(&room)["guest"], None);
        guest.media = Some(media().identity);
        room.report("guest", guest.clone(), 4, 400).unwrap();
        assert_eq!(hints(&room)["guest"], Some([2; 32]));
        room.tick(400 + DISCONNECTED_MS + 1);
        assert_eq!(hints(&room)["guest"], None);
        room.clear_media(400 + DISCONNECTED_MS + 2).unwrap();
        assert!(
            room.snapshot
                .participants
                .iter()
                .all(|p| p.source_fingerprint.is_none())
        );
        room.select_media(media(), report(), 3000).unwrap();
        assert_ne!(room.snapshot.generation, guest.generation);
        room.report("guest", guest, 5, 3100).unwrap();
        assert_eq!(hints(&room)["guest"], None);
        room.remove("guest", 3200).unwrap();
        assert!(!hints(&room).contains_key("guest"));
    }

    #[test]
    fn source_hint_wire_shape_is_fixed_and_versioned() {
        assert_eq!(ALPN, b"nova/party/6");
        let report = LocalReport {
            source_fingerprint: Some([9; 32]),
            ..Default::default()
        };
        let bytes = postcard::to_allocvec(&report).unwrap();
        let decoded: LocalReport = crate::wire::decode(&bytes).unwrap();
        assert_eq!(decoded.source_fingerprint, Some([9; 32]));
        assert!(bytes.len() < 128);
    }
}

#[cfg(test)]
mod speed_tests {
    use super::tests::{media, report, room};
    use super::*;
    use crate::wire::ControlIntent;

    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn rate_changes_keep_position_pause_and_future_start_and_survive_media_resets() {
        let mut room = room();
        room.command(HostCommand::SetRate(1.5), 500).unwrap();
        assert_eq!(room.snapshot.timeline.anchor_ms, 1_000);
        close(room.snapshot.timeline.position_at(500.0), 10.0);
        close(room.snapshot.timeline.position_at(2_000.0), 11.5);
        room.command(HostCommand::SetRate(2.0), 2_000).unwrap();
        close(room.snapshot.timeline.position, 11.5);
        close(room.snapshot.timeline.position_at(2_500.0), 12.5);
        assert!(!room.snapshot.timeline.paused);
        room.command(HostCommand::SetPaused(true), 2_500).unwrap();
        room.command(HostCommand::SetRate(0.5), 2_600).unwrap();
        assert!(room.snapshot.timeline.paused);
        close(room.snapshot.timeline.position_at(10_000.0), 12.5);
        room.clear_media(2_700).unwrap();
        close(room.snapshot.timeline.target_rate, 0.5);
        room.command(HostCommand::StepRate(1), 2_800).unwrap();
        assert!(room.snapshot.timeline.paused);
        close(room.snapshot.timeline.target_rate, 0.55);
        room.prepare_media(
            PartyMedia {
                duration: 0.0,
                ..media()
            },
            2_900,
        )
        .unwrap();
        close(room.snapshot.timeline.target_rate, 0.55);
        room.select_media_for_generation(room.snapshot.generation, media(), report(), 3_000)
            .unwrap();
        close(room.snapshot.timeline.target_rate, 0.55);
        room.command(HostCommand::ResetRate, 3_100).unwrap();
        close(room.snapshot.timeline.target_rate, 1.0);
        // A new room owns its own default; there is no process-wide speed state.
        close(super::tests::room().snapshot.timeline.target_rate, 1.0);
    }

    #[test]
    fn rate_steps_use_host_target_once_and_follow_permission_generation_and_bounds() {
        let mut room = room();
        room.join("guest", "Guest".into(), 1, 10).unwrap();
        let speed = |command| ControlIntent::Playback(command);
        let denied = room
            .control(
                "guest",
                1,
                0,
                Some(1),
                speed(HostCommand::SetRate(1.5)),
                100,
            )
            .unwrap_err();
        assert_eq!(
            denied.downcast_ref::<ControlRejection>().unwrap().reason,
            ControlRejectionReason::PermissionDenied
        );
        room.set_control_policy(ControlPolicy::Everyone, 110)
            .unwrap();
        let revision = room.snapshot.control_revision;
        room.control(
            "guest",
            1,
            revision,
            Some(2),
            speed(HostCommand::SetRate(1.5)),
            200,
        )
        .unwrap();
        room.control(
            "guest",
            1,
            revision,
            Some(3),
            speed(HostCommand::StepRate(1)),
            300,
        )
        .unwrap();
        close(room.snapshot.timeline.target_rate, 1.55);
        assert!(
            room.control(
                "guest",
                1,
                revision,
                Some(3),
                speed(HostCommand::StepRate(1)),
                400
            )
            .is_err()
        );
        close(room.snapshot.timeline.target_rate, 1.55);
        room.control(
            "guest",
            1,
            revision,
            Some(4),
            speed(HostCommand::StepRate(1)),
            500,
        )
        .unwrap();
        close(room.snapshot.timeline.target_rate, 1.6);
        assert_eq!(
            room.snapshot.control_revision, revision,
            "rate changes do not invalidate concurrent authorized commands"
        );
        for (index, command) in [
            HostCommand::SetRate(f64::NAN),
            HostCommand::SetRate(f64::INFINITY),
            HostCommand::SetRate(0.49),
            HostCommand::SetRate(2.01),
            HostCommand::StepRate(0),
            HostCommand::StepRate(2),
            HostCommand::StepRate(i32::MIN),
        ]
        .into_iter()
        .enumerate()
        {
            let rejected = room
                .control(
                    "guest",
                    1,
                    revision,
                    Some(10 + index as u64),
                    speed(command),
                    600 + index as u64 * 100,
                )
                .unwrap_err();
            assert_eq!(
                rejected.downcast_ref::<ControlRejection>().unwrap().reason,
                ControlRejectionReason::InvalidIntent
            );
            close(room.snapshot.timeline.target_rate, 1.6);
        }
        room.command(HostCommand::SetRate(2.0), 1_300).unwrap();
        room.command(HostCommand::StepRate(1), 1_400).unwrap();
        close(room.snapshot.timeline.target_rate, 2.0);
        room.command(HostCommand::SetRate(0.5), 1_500).unwrap();
        room.command(HostCommand::StepRate(-1), 1_600).unwrap();
        close(room.snapshot.timeline.target_rate, 0.5);
        room.clear_media(1_700).unwrap();
        let stale = room
            .control(
                "guest",
                1,
                revision,
                Some(30),
                speed(HostCommand::ResetRate),
                1_800,
            )
            .unwrap_err();
        assert_eq!(
            stale.downcast_ref::<ControlRejection>().unwrap().reason,
            ControlRejectionReason::StaleGeneration
        );
        let generation = room.snapshot.generation;
        room.control(
            "guest",
            generation,
            revision,
            Some(31),
            speed(HostCommand::SetRate(1.5)),
            1_900,
        )
        .unwrap();
        assert!(
            room.snapshot.media.is_none(),
            "shared speed is editable in the lobby"
        );
        room.set_control_policy(ControlPolicy::HostOnly, 2_000)
            .unwrap();
        let revoked = room
            .control(
                "guest",
                generation,
                revision,
                Some(32),
                speed(HostCommand::ResetRate),
                2_100,
            )
            .unwrap_err();
        assert_eq!(
            revoked.downcast_ref::<ControlRejection>().unwrap().reason,
            ControlRejectionReason::StaleControlRevision
        );
        close(room.snapshot.timeline.target_rate, 1.5);
        assert_eq!(ROOM_IDLE_MS, 4 * 60 * 60 * 1_000);
        assert_eq!(ROOM_MAX_LIFETIME_MS, 24 * 60 * 60 * 1_000);
        assert_eq!(HOST_TIMEOUT_MS, 30_000);
    }

    #[test]
    fn ready_reserve_is_two_real_seconds_at_fastest_correction_capped_by_remaining() {
        for base in [0.5, 1.0, 1.5, 2.0] {
            let reserve = 2.0 * base * 1.03;
            let mut local = report();
            local.buffered_ahead = reserve - 1e-6;
            assert!(!ready_for_media(&media(), 1, base, &local));
            local.buffered_ahead = reserve;
            assert!(ready_for_media(&media(), 1, base, &local));
            local.position = 119.5;
            local.buffered_ahead = 0.5;
            assert!(ready_for_media(&media(), 1, base, &local));
            local.buffered_ahead = 0.49;
            assert!(!ready_for_media(&media(), 1, base, &local));
        }
        let mut room = room();
        let reserve = LocalReport {
            buffered_ahead: 2.1,
            ..report()
        };
        room.local_report(reserve.clone(), 100).unwrap();
        room.command(HostCommand::SetRate(1.5), 200).unwrap();
        assert!(!room.members["host"].participant.ready);
        room.local_report(reserve, 1_000).unwrap();
        assert!(
            room.snapshot.timeline.paused,
            "a faster target respects the unchanged buffering debounce"
        );
        let held_position = room.snapshot.timeline.position;
        room.command(HostCommand::SetRate(0.5), 1_100).unwrap();
        assert!(room.snapshot.timeline.paused);
        close(room.snapshot.timeline.position, held_position);
        room.local_report(report(), 1_600).unwrap();
        assert!(!room.snapshot.timeline.paused);
        assert_eq!(room.snapshot.timeline.anchor_ms, 2_600);
        close(room.snapshot.timeline.target_rate, 0.5);
    }

    #[test]
    fn playing_drift_edges_are_symmetric_wall_time_at_every_target_rate() {
        for base in [0.5, 1.0, 1.5, 2.0] {
            for sign in [-1.0, 1.0] {
                for (wall_gap, seek, corrected) in [
                    (0.15 - 1e-6, false, false),
                    (0.15, false, false),
                    (0.15 + 1e-6, false, true),
                    (1.25 - 1e-6, false, true),
                    (1.25, false, true),
                    (1.25 + 1e-6, true, false),
                ] {
                    let mut snapshot = room().snapshot;
                    snapshot.timeline = Timeline {
                        position: 20.0 + sign * wall_gap * base,
                        anchor_ms: 0,
                        paused: false,
                        target_rate: base,
                    };
                    let local = LocalReport {
                        position: 20.0,
                        ..report()
                    };
                    let adjustment = drift_correction(&snapshot, &local, 0);
                    assert!(!adjustment.paused);
                    assert_eq!(
                        adjustment.seek_to.is_some(),
                        seek,
                        "base={base} sign={sign} wall_gap={wall_gap}"
                    );
                    close(
                        adjustment.rate,
                        if corrected {
                            base * if sign > 0.0 { 1.03 } else { 0.97 }
                        } else {
                            base
                        },
                    );
                }
            }
        }
    }

    #[test]
    fn stationary_alignment_uses_media_tolerance_and_scheduled_start_switches_to_wall_time() {
        for base in [0.5, 1.0, 1.5, 2.0] {
            for state in ["paused", "buffering", "scheduled", "disconnected", "ended"] {
                for sign in [-1.0, 1.0] {
                    for gap in [0.15 - 1e-6, 0.15, 0.15 + 1e-6] {
                        let mut snapshot = room().snapshot;
                        snapshot.timeline = Timeline {
                            position: 20.0 + sign * gap,
                            anchor_ms: if state == "scheduled" { 1_000 } else { 0 },
                            paused: state == "paused",
                            target_rate: base,
                        };
                        snapshot.connected = state != "disconnected";
                        snapshot.ended = state == "ended";
                        let local = LocalReport {
                            position: 20.0,
                            buffering: state == "buffering",
                            ..report()
                        };
                        let adjustment = drift_correction(&snapshot, &local, 0);
                        assert!(adjustment.paused);
                        assert_eq!(
                            adjustment.seek_to.is_some(),
                            gap > 0.15,
                            "base={base} state={state} sign={sign} gap={gap}"
                        );
                        close(adjustment.rate, base);
                    }
                }
            }
            let mut snapshot = room().snapshot;
            snapshot.timeline = Timeline {
                position: 20.2,
                anchor_ms: 1_000,
                paused: false,
                target_rate: base,
            };
            let local = LocalReport {
                position: 20.0,
                ..report()
            };
            assert_eq!(drift_correction(&snapshot, &local, 999).seek_to, Some(20.2));
            let at_start = drift_correction(&snapshot, &local, 1_000);
            assert!(!at_start.paused);
            assert_eq!(at_start.seek_to, None);
            close(
                at_start.rate,
                if 0.2 / base > 0.15 { base * 1.03 } else { base },
            );
        }
    }

    #[test]
    fn changing_target_reclassifies_drift_immediately_without_moving_the_position() {
        let mut room = room();
        room.snapshot.timeline = Timeline {
            position: 20.2,
            anchor_ms: 0,
            paused: false,
            target_rate: 2.0,
        };
        let local = LocalReport {
            position: 20.0,
            ..report()
        };
        close(drift_correction(&room.snapshot, &local, 0).rate, 2.0);
        room.command(HostCommand::SetRate(0.5), 0).unwrap();
        close(room.snapshot.timeline.position, 20.2);
        close(drift_correction(&room.snapshot, &local, 0).rate, 0.515);
        room.snapshot.timeline.position = 21.0;
        room.command(HostCommand::SetRate(2.0), 0).unwrap();
        assert!(
            drift_correction(&room.snapshot, &local, 0)
                .seek_to
                .is_none()
        );
        room.command(HostCommand::SetRate(0.5), 0).unwrap();
        assert_eq!(
            drift_correction(&room.snapshot, &local, 0).seek_to,
            Some(21.0)
        );
    }
}
