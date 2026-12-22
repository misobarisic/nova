//! Append-shaped, profile-owned playback sessions and honest viewing summaries.
//!
//! Existing progress is intentionally never imported: it cannot tell us when or
//! how long somebody watched. Each session has its own durable key, so later
//! recaps can grow without replacing the whole history on every checkpoint.
use super::*;
use nova_ui_shared::{JournalBridge, JournalMonthRow, JournalSessionRow, JournalTitleRow};
use std::collections::BTreeMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(super) const PREFIX: &str = "viewing_journal:v1:";
const CHECKPOINT_SECONDS: f64 = 15.0;
const LOAD_RETRY_DELAY: Duration = Duration::from_secs(5);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
// Final checkpoints serialize only with projections of the same owner. A
// background archive for another profile must not hold up local Stop.
type WriterRefs = HashMap<String, std::sync::Weak<Mutex<()>>>;
static WRITERS: LazyLock<Mutex<WriterRefs>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn writer(owner: &profiles::ProfileStore) -> Arc<Mutex<()>> {
    let mut writers = WRITERS.lock().unwrap();
    writers.retain(|_, writer| writer.strong_count() > 0);
    let key = owner.domain(activity_sync::STATS);
    if let Some(writer) = writers.get(&key).and_then(std::sync::Weak::upgrade) {
        return writer;
    }
    let writer = Arc::new(Mutex::new(()));
    writers.insert(key, Arc::downgrade(&writer));
    writer
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct ViewingSession {
    id: String,
    media_type: String,
    title_id: String,
    episode_id: String,
    title: String,
    episode: String,
    started_at: u64,
    updated_at: u64,
    ended_at: Option<u64>,
    watched_seconds: f64,
    /// UTC month allocations keep a session spanning New Year in both recaps.
    months: BTreeMap<String, f64>,
    days: BTreeMap<u64, f64>,
    completed_at: Option<u64>,
    #[serde(default)]
    title_completed_at: Option<u64>,
    rewatch: bool,
    #[serde(default)]
    replay: Option<previously_watched::ReplayEvidence>,
    #[serde(default)]
    viewing_run_start: bool,
    // The fields below were added later. Records without them stay valid, and
    // an older version that continues a session keeps their last values (it
    // preserves fields it does not know), so they can lag behind the totals.
    /// The device's offset from UTC when the session started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    utc_offset_minutes: Option<i32>,
    /// Watched seconds per hour of the device's own clock, counted from the
    /// Unix epoch: `key / 24` is the local day, `key % 24` the hour of it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hours: BTreeMap<u64, f64>,
    /// What was known about the title at the start, so later summaries do not
    /// depend on caches that can be cleaned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    genres: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    poster_url: String,
}

#[cfg(test)]
/// Seconds the per-hour record may lack before the session counts as one that
/// an older version continued.
const HOURS_TOLERANCE: f64 = 1.0;

impl ViewingSession {
    #[cfg(test)]
    /// Watched seconds per day: the device's own days where every second has
    /// its hour, otherwise the UTC days every record keeps. Stored values can
    /// be invalid or zero; those days are left out.
    fn day_seconds(&self) -> Vec<(i64, f64)> {
        let usable = |seconds: &f64| seconds.is_finite() && *seconds > 0.0;
        if !self.has_local_days() {
            return self
                .days
                .iter()
                .filter(|(_, seconds)| usable(seconds))
                .map(|(day, seconds)| (*day as i64, *seconds))
                .collect();
        }
        let mut days = BTreeMap::<i64, f64>::new();
        for (hour, seconds) in self.hours.iter().filter(|(_, seconds)| usable(seconds)) {
            *days.entry((hour / 24) as i64).or_default() += seconds;
        }
        days.into_iter().collect()
    }

    #[cfg(test)]
    fn has_local_days(&self) -> bool {
        self.utc_offset_minutes.is_some()
            && !self.hours.is_empty()
            && self.hours.values().sum::<f64>() + HOURS_TOLERANCE >= self.watched_seconds
    }

    #[cfg(test)]
    /// Seconds since the epoch on the clock this session's days follow.
    fn clock(&self, at: u64) -> u64 {
        local_clock(
            at,
            self.utc_offset_minutes
                .filter(|_| self.has_local_days())
                .unwrap_or_default(),
        )
    }

    fn matches(&self, media: &nova_playback_api::MediaIdentity) -> bool {
        self.media_type == media.media_type
            && self.title_id == media.title_id
            && self.episode_id == media.episode_id
    }

    fn seconds_in(&self, year: i32) -> f64 {
        if year == 0 {
            self.watched_seconds
        } else {
            let prefix = format!("{year:04}-");
            self.months
                .iter()
                .filter(|(month, _)| month.starts_with(&prefix))
                .map(|(_, seconds)| seconds)
                .sum()
        }
    }
}

struct ActiveSession {
    row: ViewingSession,
    owner: profiles::ProfileStore,
    last_tick: Instant,
    last_position: f64,
    was_playing: bool,
    completion_eligible: bool,
    history_known: bool,
    started_position: f64,
    media_duration: f64,
    saved_seconds: f64,
    facts_requested: bool,
}

#[derive(Default)]
pub(super) struct JournalTracker {
    active: Option<ActiveSession>,
    // Previously persisted records are loaded once per activation, not per tick.
    loaded: bool,
    retry_at: Option<Instant>,
    rows: BTreeMap<String, ViewingSession>,
    error: bool,
    sync_generation: u64,
}

fn unique_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{:x}-{nanos:x}-{:x}-{:x}",
        nova_sync::local_device().unwrap_or(u64::from(std::process::id())),
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// `at` as the clock on the wall shows it, still counted from the Unix epoch.
fn local_clock(at: u64, offset_minutes: i32) -> u64 {
    // No zone is further than 14 hours from UTC; a synced value can be anything.
    at.saturating_add_signed(i64::from(offset_minutes.clamp(-14 * 60, 14 * 60)) * 60)
}

/// The device's offset from UTC at `at`.
fn utc_offset_minutes(at: u64) -> i32 {
    use chrono::{Offset, TimeZone};
    chrono::Local
        .timestamp_opt(i64::try_from(at).unwrap_or(i64::MAX), 0)
        .earliest()
        .map_or(0, |at| at.offset().fix().local_minus_utc() / 60)
}

/// A few genres and one web address, whatever a library or a cache holds.
fn title_facts(genres: &[String], poster_url: &str) -> (Vec<String>, String) {
    let mut kept: Vec<String> = Vec::new();
    for genre in genres.iter().map(|genre| genre.trim()) {
        if !genre.is_empty() && genre.len() <= 40 && !kept.iter().any(|old| old == genre) {
            kept.push(genre.to_owned());
        }
        if kept.len() == 8 {
            break;
        }
    }
    let poster = (poster_url.starts_with("http") && poster_url.len() <= 1024)
        .then(|| poster_url.to_owned())
        .unwrap_or_default();
    (kept, poster)
}

fn year_at(at: u64) -> i32 {
    super::home::civil_from_days((at / 86400) as i64).0 as i32
}

fn month_at(at: u64) -> String {
    let (year, month, _) = super::home::civil_from_days((at / 86400) as i64);
    format!("{year:04}-{month:02}")
}

/// Count time spent watching, not distance travelled through the media. Long
/// background gaps and discontinuities (including seeks) contribute nothing.
fn watched_interval(elapsed: f64, previous: f64, position: f64, playing: bool, speed: f64) -> f64 {
    let delta = position - previous;
    if playing
        && elapsed.is_finite()
        && (0.0..=5.0).contains(&elapsed)
        && previous.is_finite()
        && position.is_finite()
        && speed.is_finite()
        && speed > 0.0
        && delta > 0.0
        && delta <= elapsed * speed * 1.5 + 0.35
    {
        // Very short position changes near pause/EOF cannot credit a full tick.
        elapsed.min(delta / speed)
    } else {
        0.0
    }
}

fn load(owner: &profiles::ProfileStore) -> Result<(BTreeMap<String, ViewingSession>, bool), ()> {
    let records = owner.scan(PREFIX).map_err(|error| {
        storage::report(error);
    })?;
    let mut result = BTreeMap::new();
    let mut unreadable = false;
    for (_, raw) in records {
        match serde_json::from_str::<ViewingSession>(&raw) {
            Ok(row) if row.watched_seconds.is_finite() && row.watched_seconds >= 0.0 => {
                result.insert(row.id.clone(), row);
            }
            _ => unreadable = true, // Preserve bad records while retaining readable sessions.
        }
    }
    Ok((result, unreadable))
}

/// Read only actual playback sessions; progress flags are never history evidence.
pub(super) fn last_time(
    owner: &profiles::ProfileStore,
    type_: &str,
    id: &str,
) -> previously_watched::Facts {
    let Ok((rows, unreadable)) = load(owner) else {
        return previously_watched::Facts::default();
    };
    let matching: Vec<_> = rows
        .values()
        .filter(|r| r.media_type == type_ && r.title_id == id && r.watched_seconds > 0.0)
        .collect();
    let now = now_secs();
    let last_at = matching
        .iter()
        .filter_map(|r| last_playback_date(r, now))
        .max();
    // A restart of an already completed episode establishes a new viewing run.
    // Never pull a completion from before that restart into its recap.
    project_last_time(matching, unreadable, last_at)
}

/// Old versions stamped Stop into updated_at, including after an overnight
/// pause. Positive UTC allocations remain actual playback evidence. The sheet
/// shows a date only, so return the corresponding midnight, never the Stop time.
fn last_playback_date(row: &ViewingSession, now: u64) -> Option<u64> {
    let first_day = row.started_at / 86400;
    let last_day = (row.updated_at / 86400).min(now / 86400);
    row.days
        .iter()
        .filter(|(day, seconds)| {
            **day >= first_day && **day <= last_day && seconds.is_finite() && **seconds > 0.0
        })
        .map(|(day, _)| *day)
        .max()
        .or_else(|| {
            row.completed_at
                .filter(|at| *at >= row.started_at && *at <= now)
                .map(|at| at / 86400)
        })
        .and_then(|day| day.checked_mul(86400))
}

fn project_last_time(
    matching: Vec<&ViewingSession>,
    unreadable: bool,
    last_at: Option<u64>,
) -> previously_watched::Facts {
    let run_start = matching
        .iter()
        .filter(|r| r.viewing_run_start)
        .map(|r| r.started_at)
        .max();
    let unknown_rewatch = matching.iter().any(|r| r.rewatch) && run_start.is_none();
    let latest = matching
        .iter()
        .filter(|r| {
            r.completed_at
                .is_some_and(|at| run_start.is_none_or(|start| at >= start))
        })
        .max_by_key(|r| (r.completed_at, r.updated_at, &r.id));
    previously_watched::Facts {
        last_at,
        completed: (!unreadable && !unknown_rewatch)
            .then_some(latest)
            .flatten()
            .map(|r| previously_watched::Completed {
                episode_id: r.episode_id.clone(),
                replay: r.replay.clone(),
            }),
    }
}

pub(super) fn validate_session(key: &str, raw: &str) -> nova_sync::Result<String> {
    let row: ViewingSession = serde_json::from_str(raw)?;
    if key.strip_prefix(PREFIX) != Some(row.id.as_str())
        || row.id.is_empty()
        || row.id.len() > 256
        || !row.watched_seconds.is_finite()
        || row.watched_seconds < 0.0
        || row.replay.as_ref().is_some_and(|e| !e.stored_valid())
        || row
            .months
            .values()
            .chain(row.days.values())
            .chain(row.hours.values())
            .any(|seconds| !seconds.is_finite() || *seconds < 0.0)
    {
        return Err(storage::Error::new(
            storage::ErrorKind::Schema,
            "invalid synced viewing session",
        )
        .into());
    }
    Ok(row.id)
}

pub(super) fn session_can_replace(old: &str, new: &str) -> nova_sync::Result<bool> {
    let old: ViewingSession = serde_json::from_str(old)?;
    let new: ViewingSession = serde_json::from_str(new)?;
    Ok(session_can_replace_rows(&old, &new))
}

fn session_can_replace_rows(old: &ViewingSession, new: &ViewingSession) -> bool {
    !((old.viewing_run_start && !new.viewing_run_start)
        || old.watched_seconds > new.watched_seconds
        || (old.title_completed_at.is_some() && new.title_completed_at.is_none())
        || (old.watched_seconds == new.watched_seconds
            && old.ended_at.is_some()
            && new.ended_at.is_none()))
}

fn persist_now(owner: &profiles::ProfileStore, row: &ViewingSession) {
    if let Err(error) = persist_captured(owner, row) {
        storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
    }
}

/// The transition writer needs an operation receipt, rather than a global
/// error counter, before it may tear down the outgoing player.
pub(super) fn persist_captured(
    owner: &profiles::ProfileStore,
    row: &ViewingSession,
) -> Result<(), String> {
    // Independent checkpoints may arrive on different workers. Never let a
    // delayed one overwrite a newer duration or a completed/finalized row.
    let writer = writer(owner);
    let _serial = writer.lock().unwrap();
    let key = format!("{PREFIX}{}", row.id);
    let prior = match owner.read(&key) {
        Ok(Some(raw)) => match serde_json::from_str::<ViewingSession>(&raw) {
            Ok(row) => Some(row),
            Err(error) => {
                tracing::warn!(%error, "unreadable viewing session preserved");
                return Err(error.to_string());
            }
        },
        Ok(None) => None,
        Err(error) => return Err(error.to_string()),
    };
    if prior.as_ref().is_some_and(|old| {
        (old.viewing_run_start && !row.viewing_run_start)
            || (old.title_completed_at.is_some() && row.title_completed_at.is_none())
            || old.watched_seconds > row.watched_seconds
            || (old.watched_seconds == row.watched_seconds
                && old.ended_at.is_some()
                && row.ended_at.is_none())
    }) {
        return Ok(());
    }
    let raw = serde_json::to_string(row).map_err(|error| error.to_string())?;
    activity_sync::persist_session(owner, &key, &raw).map_err(|error| error.to_string())
}

fn persist(owner: profiles::ProfileStore, row: ViewingSession) {
    profiles::thread::spawn(move || persist_now(&owner, &row));
}

/// A completed title only becomes a rewatch when playback starts near its
/// beginning, or resumes an unfinished rewatch recorded after that completion.
fn rewatch_state<'a>(
    rows: impl Iterator<Item = &'a ViewingSession>,
    media: &nova_playback_api::MediaIdentity,
    position: f64,
    media_duration: f64,
) -> (bool, bool) {
    let matching = rows.filter(|row| row.matches(media)).collect::<Vec<_>>();
    let completed_at = matching.iter().filter_map(|row| row.completed_at).max();
    let Some(completed_at) = completed_at else {
        return (false, true);
    };
    let resumed_rewatch = matching
        .iter()
        .any(|row| row.rewatch && row.completed_at.is_none() && row.started_at >= completed_at);
    let rewatch = resumed_rewatch || (media_duration > 0.0 && position <= media_duration * 0.2);
    (rewatch, rewatch)
}

/// A rewatched successor belongs to the same run; another completion of an
/// episode already replayed in that run establishes a later restart.
fn starts_viewing_run<'a>(
    rows: impl Iterator<Item = &'a ViewingSession>,
    media: &nova_playback_api::MediaIdentity,
) -> bool {
    let matching: Vec<_> = rows
        .filter(|r| r.media_type == media.media_type && r.title_id == media.title_id)
        .collect();
    let last_start = matching
        .iter()
        .filter(|r| r.viewing_run_start)
        .map(|r| r.started_at)
        .max();
    match last_start {
        None => true,
        Some(start) => matching.iter().any(|r| {
            r.episode_id == media.episode_id
                && r.rewatch
                && r.completed_at.is_some_and(|at| at >= start)
        }),
    }
}

impl JournalTracker {
    pub(super) fn transition_revision(&self) -> Option<(String, u64)> {
        self.active
            .as_ref()
            .map(|active| (active.row.id.clone(), active.row.watched_seconds.to_bits()))
    }
    fn ensure_loaded(&mut self, owner: &profiles::ProfileStore) {
        self.ensure_loaded_from(|| load(owner));
    }

    fn ensure_loaded_from(
        &mut self,
        read: impl FnOnce() -> Result<(BTreeMap<String, ViewingSession>, bool), ()>,
    ) {
        let recovering_active = self
            .active
            .as_ref()
            .is_some_and(|active| !active.history_known);
        self.try_load(Instant::now(), read);
        if recovering_active
            && let Some(active) = self
                .active
                .as_ref()
                .filter(|active| active.history_known && active.row.watched_seconds > 0.0)
        {
            // Persist the corrected classification even when recovery happened
            // while paused, before another watched-time checkpoint is due.
            persist(active.owner.clone(), active.row.clone());
        }
    }

    fn try_load(
        &mut self,
        now: Instant,
        read: impl FnOnce() -> Result<(BTreeMap<String, ViewingSession>, bool), ()>,
    ) {
        if self.loaded || self.retry_at.is_some_and(|retry| now < retry) {
            return;
        }
        match read() {
            Ok((rows, unreadable)) => {
                // Playback may already have created/checkpointed new sessions
                // while a transient storage read was failing. Their in-memory
                // facts are newer than any persisted copy of the same ID.
                for (id, row) in rows {
                    if self
                        .rows
                        .get(&id)
                        .is_none_or(|old| session_can_replace_rows(old, &row))
                    {
                        self.rows.insert(id, row);
                    }
                }
                self.loaded = true;
                self.retry_at = None;
                self.error = unreadable;
                self.reconcile_active_history();
            }
            Err(()) => {
                self.error = true;
                self.retry_at = Some(now + LOAD_RETRY_DELAY);
            }
        }
    }

    fn reconcile_active_history(&mut self) {
        let Some(active) = self
            .active
            .as_ref()
            .filter(|active| self.loaded && !active.history_known)
        else {
            return;
        };
        let media = nova_playback_api::MediaIdentity {
            media_type: active.row.media_type.clone(),
            title_id: active.row.title_id.clone(),
            episode_id: active.row.episode_id.clone(),
            title: active.row.title.clone(),
            episode: active.row.episode.clone(),
        };
        let (rewatch, eligible) = rewatch_state(
            self.rows.values().filter(|row| row.id != active.row.id),
            &media,
            active.started_position,
            active.media_duration,
        );
        let viewing_run_start = rewatch
            && starts_viewing_run(
                self.rows.values().filter(|row| row.id != active.row.id),
                &media,
            );
        let active = self.active.as_mut().unwrap();
        active.row.rewatch = rewatch;
        active.row.viewing_run_start |= viewing_run_start;
        active.completion_eligible = eligible;
        active.history_known = true;
        if active.row.watched_seconds > 0.0 {
            self.rows.insert(active.row.id.clone(), active.row.clone());
        }
    }

    /// Ends the active session and saves it on a worker: the caller holds
    /// the shared state lock on the UI thread, and the save reads storage and
    /// waits on the sync store's lock. `persist_captured` never lets an older
    /// copy replace a newer one, so a late worker cannot undo a later save.
    fn finish(&mut self, at: u64) {
        if let Some((owner, row)) = self.capture_finish(at) {
            persist(owner, row);
        }
    }

    fn preview_finish(&self, at: u64) -> Option<(profiles::ProfileStore, ViewingSession)> {
        let active = self.active.as_ref()?;
        if active.row.watched_seconds <= 0.0 {
            return None;
        }
        let mut row = active.row.clone();
        row.ended_at = Some(at);
        Some((active.owner.clone(), row))
    }
    fn accept_finished(&mut self, row: &ViewingSession) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.row.id == row.id)
        {
            self.active = None;
        }
        if self
            .rows
            .get(&row.id)
            .is_none_or(|current| current.watched_seconds <= row.watched_seconds)
        {
            self.rows.insert(row.id.clone(), row.clone());
        }
    }
    fn capture_finish(&mut self, at: u64) -> Option<(profiles::ProfileStore, ViewingSession)> {
        if let Some(mut active) = self.active.take()
            && active.row.watched_seconds > 0.0
        {
            active.row.ended_at = Some(at);
            // Finalization is not another playback observation. Preserve the
            // actual last-watched date even after a long pause.
            self.rows.insert(active.row.id.clone(), active.row.clone());
            // Finalization is durable before Stop, profile switch or process
            // shutdown returns; background checkpoints cannot overwrite it.
            return Some((active.owner, active.row));
        }
        None
    }

    fn observe(
        &mut self,
        media: nova_playback_api::MediaIdentity,
        owner: profiles::ProfileStore,
        position: f64,
        media_duration: f64,
        playing: bool,
        speed: f64,
    ) -> bool {
        let at = now_secs();
        self.ensure_loaded(&owner);
        if self
            .active
            .as_ref()
            .is_some_and(|active| !active.row.matches(&media) || active.owner != owner)
        {
            self.finish(at);
        }
        let tick = Instant::now();
        if self.active.is_none() {
            if !playing {
                return false;
            }
            let (rewatch, completion_eligible) =
                rewatch_state(self.rows.values(), &media, position, media_duration);
            let viewing_run_start =
                rewatch && self.loaded && starts_viewing_run(self.rows.values(), &media);
            self.active = Some(ActiveSession {
                row: ViewingSession {
                    id: unique_id(),
                    media_type: media.media_type,
                    title_id: media.title_id,
                    episode_id: media.episode_id,
                    title: media.title,
                    episode: media.episode,
                    started_at: at,
                    updated_at: at,
                    ended_at: None,
                    watched_seconds: 0.0,
                    months: BTreeMap::new(),
                    days: BTreeMap::new(),
                    completed_at: None,
                    title_completed_at: None,
                    rewatch,
                    replay: None,
                    viewing_run_start,
                    utc_offset_minutes: Some(utc_offset_minutes(at)),
                    hours: BTreeMap::new(),
                    genres: Vec::new(),
                    poster_url: String::new(),
                },
                owner,
                last_tick: tick,
                last_position: position,
                was_playing: playing,
                completion_eligible: self.loaded && completion_eligible,
                history_known: self.loaded,
                started_position: position,
                media_duration,
                saved_seconds: -CHECKPOINT_SECONDS,
                facts_requested: false,
            });
            return false;
        }
        if media_duration.is_finite() && media_duration > 0.0 {
            self.active.as_mut().unwrap().media_duration = media_duration;
        }
        self.reconcile_active_history();
        let restart_boundary = self
            .active
            .as_ref()
            .filter(|active| {
                active.history_known
                    && !active.completion_eligible
                    && media_duration > 0.0
                    && (position <= media_duration * 0.2
                        || active.started_position <= media_duration * 0.2)
            })
            .is_some_and(|active| {
                starts_viewing_run(
                    self.rows.values().filter(|row| row.id != active.row.id),
                    &nova_playback_api::MediaIdentity {
                        media_type: active.row.media_type.clone(),
                        title_id: active.row.title_id.clone(),
                        episode_id: active.row.episode_id.clone(),
                        ..Default::default()
                    },
                )
            });
        let active = self.active.as_mut().unwrap();
        let watched = watched_interval(
            tick.duration_since(active.last_tick).as_secs_f64(),
            active.last_position,
            position,
            playing && active.was_playing,
            speed,
        );
        active.last_tick = tick;
        active.last_position = position;
        active.was_playing = playing;
        if active.history_known
            && !active.completion_eligible
            && media_duration > 0.0
            && (position <= media_duration * 0.2 || active.started_position <= media_duration * 0.2)
        {
            active.row.rewatch = true;
            active.row.viewing_run_start |= restart_boundary;
            active.completion_eligible = true;
        }
        if watched <= 0.0 {
            return false;
        }
        active.row.watched_seconds += watched;
        active.row.updated_at = at;
        *active.row.months.entry(month_at(at)).or_default() += watched;
        *active.row.days.entry(at / 86400).or_default() += watched;
        // The offset is read again: summer time can start during a film.
        *active
            .row
            .hours
            .entry(local_clock(at, utc_offset_minutes(at)) / 3600)
            .or_default() += watched;
        let completed = active.completion_eligible
            && media_duration.is_finite()
            && media_duration > 0.0
            && position >= media_duration * 0.9
            && active.row.watched_seconds >= (media_duration * 0.1).min(30.0);
        let new_completion = completed && active.row.completed_at.is_none();
        if new_completion {
            active.row.completed_at = Some(at);
        }
        self.rows.insert(active.row.id.clone(), active.row.clone());
        if new_completion || active.row.watched_seconds - active.saved_seconds >= CHECKPOINT_SECONDS
        {
            active.saved_seconds = active.row.watched_seconds;
            persist(active.owner.clone(), active.row.clone());
        }
        new_completion
    }
}

impl Bridge {
    pub(super) fn reload_synced_viewing_journal(&self) {
        let bridge = self.clone();
        let owner = profiles::ProfileStore::capture();
        let generation = {
            let mut state = self.shared.lock().unwrap();
            state.viewing_journal.sync_generation =
                state.viewing_journal.sync_generation.wrapping_add(1);
            state.viewing_journal.sync_generation
        };
        // Session archives can be large. Decode them outside the UI lock and
        // preserve newer active/checkpoint state if playback advances meanwhile.
        profiles::thread::spawn(move || {
            let deleted = match activity_sync::project_sessions(&owner) {
                Ok(deleted) => deleted,
                Err(error) => {
                    storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
                    return;
                }
            };
            let loaded = load(&owner);
            let _ = profiles::invoke_from_event_loop(move || {
                if bridge
                    .shared
                    .lock()
                    .unwrap()
                    .viewing_journal
                    .sync_generation
                    != generation
                {
                    return;
                }
                if let Ok((rows, unreadable)) = loaded {
                    let mut state = bridge.shared.lock().unwrap();
                    let tracker = &mut state.viewing_journal;
                    for id in &deleted {
                        tracker.rows.remove(id);
                    }
                    if tracker
                        .active
                        .as_ref()
                        .is_some_and(|active| deleted.contains(&active.row.id))
                    {
                        tracker.active = None;
                    }
                    for (id, row) in rows {
                        if tracker
                            .rows
                            .get(&id)
                            .is_none_or(|old| session_can_replace_rows(old, &row))
                        {
                            tracker.rows.insert(id, row);
                        }
                    }
                    if let Some(active) = &tracker.active
                        && active.row.watched_seconds > 0.0
                    {
                        tracker
                            .rows
                            .insert(active.row.id.clone(), active.row.clone());
                    }
                    tracker.loaded = true;
                    tracker.error = unreadable;
                    tracker.retry_at = None;
                    tracker.reconcile_active_history();
                    drop(state);
                    if bridge
                        .app()
                        .is_some_and(|app| app.global::<JournalBridge>().get_open())
                    {
                        bridge.refresh_viewing_journal();
                    }
                } else {
                    let mut state = bridge.shared.lock().unwrap();
                    state.viewing_journal.loaded = false;
                    state.viewing_journal.error = true;
                    state.viewing_journal.retry_at = Some(Instant::now() + LOAD_RETRY_DELAY);
                }
            });
        });
    }

    pub(super) fn setup_viewing_journal(&self) {
        let Some(app) = self.app() else { return };
        let journal = app.global::<JournalBridge>();
        let bridge = self.clone();
        journal.on_opened(move || bridge.refresh_viewing_journal());
        let bridge = self.clone();
        journal.on_select_year(move |year| {
            let Some(app) = bridge.app() else { return };
            let journal = app.global::<JournalBridge>();
            journal.set_year(if year == 0 {
                0
            } else {
                year.clamp(journal.get_oldest_year(), journal.get_current_year())
            });
            bridge.refresh_viewing_journal();
        });
    }

    /// Called after a native player tick, before the playback intent is retired.
    pub(super) fn note_viewing_journal(&self) {
        let Some(app) = self.app() else { return };
        if !app.get_player_open() {
            self.finish_viewing_journal_detached();
            return;
        }
        if !app.get_playback_started() {
            return;
        }
        let Some(media) = self.current_playback_identity() else {
            return;
        };
        let readiness = self.player.playback_readiness();
        self.note_journal_observation(
            media,
            f64::from(app.get_position()),
            f64::from(app.get_duration()),
            !app.get_is_paused() && !readiness.buffering && !readiness.ended,
            f64::from(self.player.effective_playback_speed()),
        );
    }

    /// Playback backends supply actual observations without fabricating native-player state.
    pub(super) fn note_journal_observation(
        &self,
        media: nova_playback_api::MediaIdentity,
        position: f64,
        duration: f64,
        playing: bool,
        speed: f64,
    ) {
        if self.last_time_replay_active() {
            return;
        }
        let replay = self.last_time_playback_evidence(duration);
        let new_completion = self.shared.lock().unwrap().viewing_journal.observe(
            media.clone(),
            profiles::ProfileStore::capture(),
            position,
            duration,
            playing,
            speed,
        );
        self.request_journal_title_facts();
        if let Some(replay) = replay {
            let mut state = self.shared.lock().unwrap();
            if let Some(active) = state.viewing_journal.active.as_mut() {
                active.row.replay = Some(replay);
            }
        }
        if new_completion {
            // Metadata I/O stays outside Shared's lock. The ordinary progress
            // tick runs after this observer, so project only this newly observed
            // completion while checking the same title-completion rule as Library.
            let episodes =
                read_episodes_cache_for(&media.media_type, &media.title_id).unwrap_or_default();
            let mut state = self.shared.lock().unwrap();
            let is_rewatch = state
                .viewing_journal
                .active
                .as_ref()
                .is_some_and(|active| active.row.rewatch);
            if completed_title_run(&media, &episodes, &state.progress, today_days(), is_rewatch) {
                let tracker = &mut state.viewing_journal;
                if let Some(active) = tracker.active.as_mut() {
                    active.row.title_completed_at = active.row.completed_at;
                    tracker
                        .rows
                        .insert(active.row.id.clone(), active.row.clone());
                    persist(active.owner.clone(), active.row.clone());
                }
            }
        }
    }

    /// Notes the title's genres and poster on a session that just started.
    /// The saved details are read on a worker, once per session.
    fn request_journal_title_facts(&self) {
        let (id, media_type, title_id, library) = {
            let mut state = self.shared.lock().unwrap();
            let Some(active) = state
                .viewing_journal
                .active
                .as_mut()
                .filter(|active| !active.facts_requested)
            else {
                return;
            };
            active.facts_requested = true;
            let row = &active.row;
            let (id, media_type, title_id) =
                (row.id.clone(), row.media_type.clone(), row.title_id.clone());
            let library = state
                .entries
                .iter()
                .find(|entry| entry.type_ == media_type && entry.id == title_id)
                .map(|entry| (entry.genres.clone(), entry.poster_url.clone()))
                .unwrap_or_default();
            (id, media_type, title_id, library)
        };
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let header = detail::read_meta_header_for(&media_type, &title_id).unwrap_or_default();
            let (mut genres, mut poster) = title_facts(&library.0, &library.1);
            let (cached_genres, cached_poster) = title_facts(&header.genres, &header.poster_url);
            if genres.is_empty() {
                genres = cached_genres;
            }
            if poster.is_empty() {
                poster = cached_poster;
            }
            let _ = profiles::invoke_from_event_loop(move || {
                let mut state = bridge.shared.lock().unwrap();
                // The next checkpoint saves them with the session.
                if let Some(active) = state
                    .viewing_journal
                    .active
                    .as_mut()
                    .filter(|active| active.row.id == id)
                {
                    active.row.genres = genres;
                    active.row.poster_url = poster;
                }
            });
        });
    }

    /// Ends the active session and returns once it is saved: shutdown, a
    /// profile switch and casting take over only after that. Saves outside
    /// the shared state lock.
    pub(super) fn finish_viewing_journal(&self) {
        let captured = self
            .shared
            .lock()
            .unwrap()
            .viewing_journal
            .capture_finish(now_secs());
        if let Some((owner, row)) = captured {
            persist_now(&owner, &row);
        }
    }

    /// Ends the active session and saves it on a worker (player close, the
    /// next episode taking over).
    pub(super) fn finish_viewing_journal_detached(&self) {
        self.shared
            .lock()
            .unwrap()
            .viewing_journal
            .finish(now_secs());
    }

    pub(super) fn preview_policy_journal(
        &self,
    ) -> Option<(profiles::ProfileStore, ViewingSession)> {
        self.shared
            .lock()
            .unwrap()
            .viewing_journal
            .preview_finish(now_secs())
    }
    pub(super) fn accept_policy_journal(&self, row: &ViewingSession) {
        self.shared
            .lock()
            .unwrap()
            .viewing_journal
            .accept_finished(row);
    }
    pub(super) fn capture_profile_journal(
        &self,
    ) -> Option<(profiles::ProfileStore, ViewingSession)> {
        self.shared
            .lock()
            .unwrap()
            .viewing_journal
            .capture_finish(now_secs())
    }

    /// Scan the profile's sessions on a worker. Otherwise the UI thread
    /// scanned and parsed all of them, holding the shared state lock, the
    /// first time playback or the Journal page needed them, and again after
    /// every profile switch.
    pub(super) fn preload_viewing_journal(&self) {
        static LOADING: AtomicBool = AtomicBool::new(false);
        {
            let state = self.shared.lock().unwrap();
            let tracker = &state.viewing_journal;
            if tracker.loaded || tracker.retry_at.is_some_and(|at| Instant::now() < at) {
                return;
            }
        }
        if LOADING.swap(true, Ordering::AcqRel) {
            return;
        }
        let bridge = self.clone();
        let owner = profiles::ProfileStore::capture();
        profiles::thread::spawn(move || {
            let loaded = load(&owner);
            let _ = profiles::invoke_from_event_loop(move || {
                LOADING.store(false, Ordering::Release);
                if profiles::ProfileStore::capture() != owner {
                    return;
                }
                bridge
                    .shared
                    .lock()
                    .unwrap()
                    .viewing_journal
                    .ensure_loaded_from(|| loaded);
                if bridge
                    .app()
                    .is_some_and(|app| app.global::<JournalBridge>().get_open())
                {
                    bridge.render_viewing_journal();
                }
            });
        });
    }

    /// Opening the page explicitly retries a failed scan.
    pub(super) fn refresh_viewing_journal(&self) {
        self.shared.lock().unwrap().viewing_journal.retry_at = None;
        self.preload_viewing_journal();
        self.render_viewing_journal();
    }

    /// Show what is loaded; `preload_viewing_journal` renders again once
    /// the scan is in.
    fn render_viewing_journal(&self) {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        if profile_policy::entry_blocked() {
            return;
        }
        let Some(app) = self.app() else { return };
        let journal = app.global::<JournalBridge>();
        let now_year = year_at(now_secs());
        journal.set_current_year(now_year);
        let mut state = self.shared.lock().unwrap();
        let tracker = &mut state.viewing_journal;
        let oldest = tracker
            .rows
            .values()
            .map(|row| year_at(row.started_at))
            .min()
            .unwrap_or(now_year)
            .min(now_year);
        journal.set_oldest_year(oldest);
        let year = journal.get_year();
        let summary = summarize(
            tracker.rows.values().filter(|r| {
                policy
                    .as_ref()
                    .is_ok_and(|policy| policy.allows(&r.media_type, &r.title_id))
            }),
            year,
        );
        journal.set_error(if tracker.error {
            text::tr(
                "Some viewing sessions could not be read. Your saved records have been preserved.",
            )
            .into()
        } else {
            SharedString::default()
        });
        journal.set_watched(text::journal_duration(summary.seconds).into());
        journal.set_session_count(summary.sessions.len().min(i32::MAX as usize) as i32);
        journal.set_title_count(summary.titles.len().min(i32::MAX as usize) as i32);
        journal.set_completion_count(summary.completions.min(i32::MAX as usize) as i32);
        journal.set_rewatch_count(summary.rewatches.min(i32::MAX as usize) as i32);
        journal.set_active_days(summary.active_days.min(i32::MAX as usize) as i32);
        journal.set_sessions(
            Rc::new(VecModel::from(
                summary
                    .sessions
                    .into_iter()
                    .take(100)
                    .map(|row| JournalSessionRow {
                        id: row.id.clone().into(),
                        title: row.title.clone().into(),
                        episode: row.episode.clone().into(),
                        date: text::journal_date(row.started_at, true).into(),
                        watched: text::journal_duration(row.seconds_in(year)).into(),
                        completed: row
                            .completed_at
                            .is_some_and(|at| year == 0 || year_at(at) == year),
                        rewatch: row.rewatch,
                    })
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        journal.set_titles(
            Rc::new(VecModel::from(
                summary
                    .titles
                    .into_iter()
                    .take(50)
                    .map(|row| JournalTitleRow {
                        title: row.title.into(),
                        is_movie: row.is_movie,
                        first_date: text::journal_date(row.first, false).into(),
                        finished_date: row
                            .finished
                            .map(|at| text::journal_date(at, false))
                            .unwrap_or_default()
                            .into(),
                        watched: text::journal_duration(row.seconds).into(),
                        sessions: row.sessions.min(i32::MAX as usize) as i32,
                        rewatches: row.rewatches.min(i32::MAX as usize) as i32,
                    })
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        let max_month = summary
            .months
            .iter()
            .copied()
            .fold(0.0_f64, f64::max)
            .max(1.0);
        journal.set_months(
            Rc::new(VecModel::from(
                summary
                    .months
                    .into_iter()
                    .enumerate()
                    .map(|(index, seconds)| JournalMonthRow {
                        label: format!("{:02}", index + 1).into(),
                        fraction: (seconds / max_month) as f32,
                        watched: text::journal_duration(seconds).into(),
                    })
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
    }
}

/// A session finishing an episode is weaker evidence than finishing a title.
/// Unknown metadata never dates a series finish. Future releases remain outside
/// the available-episode run, matching the Library's existing completion rule.
fn completed_title_run(
    media: &nova_playback_api::MediaIdentity,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    today: i64,
    is_rewatch: bool,
) -> bool {
    // Replaying one already-watched episode does not finish another series
    // run. Existing watched flags cannot establish full-series rewatch coverage.
    if is_rewatch && media.media_type != "movie" {
        return false;
    }
    if media.media_type != "movie"
        && !episodes
            .iter()
            .any(|episode| episode.id == media.episode_id)
    {
        return false;
    }
    let mut projected = progress.clone();
    let current = projected
        .entry(progress_map_key(&media.title_id, &media.episode_id))
        .or_default();
    current.series_id = media.title_id.clone();
    current.episode_id = media.episode_id.clone();
    current.watched = true;
    library_title_completed(
        &media.media_type,
        &media.title_id,
        episodes,
        &projected,
        today,
    )
}

#[derive(Default)]
struct TitleSummary {
    title: String,
    is_movie: bool,
    first: u64,
    finished: Option<u64>,
    seconds: f64,
    sessions: usize,
    rewatches: usize,
}

struct Summary<'a> {
    seconds: f64,
    sessions: Vec<&'a ViewingSession>,
    titles: Vec<TitleSummary>,
    months: [f64; 12],
    completions: usize,
    rewatches: usize,
    active_days: usize,
}

fn summarize<'a>(rows: impl Iterator<Item = &'a ViewingSession>, year: i32) -> Summary<'a> {
    let mut summary = Summary {
        seconds: 0.0,
        sessions: Vec::new(),
        titles: Vec::new(),
        months: [0.0; 12],
        completions: 0,
        rewatches: 0,
        active_days: 0,
    };
    let mut titles: BTreeMap<(&str, &str), TitleSummary> = BTreeMap::new();
    let mut days = HashSet::new();
    let mut first_dates: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    for row in rows {
        let first = first_dates
            .entry((&row.media_type, &row.title_id))
            .or_insert(row.started_at);
        *first = (*first).min(row.started_at);
        let seconds = row.seconds_in(year);
        if seconds <= 0.0 {
            continue;
        }
        summary.seconds += seconds;
        summary.sessions.push(row);
        // Dates describe observed sessions; a resumed title does not acquire a
        // fabricated historical start date from old episode progress.
        days.extend(
            row.days
                .keys()
                .copied()
                .filter(|day| year == 0 || year_at(day * 86400) == year),
        );
        let completed = row
            .completed_at
            .filter(|at| year == 0 || year_at(*at) == year);
        summary.completions += usize::from(completed.is_some());
        summary.rewatches += usize::from(completed.is_some() && row.rewatch);
        let title = titles
            .entry((&row.media_type, &row.title_id))
            .or_insert_with(|| TitleSummary {
                title: row.title.clone(),
                is_movie: row.media_type == "movie",
                first: row.started_at,
                ..Default::default()
            });
        title.first = title.first.min(row.started_at);
        title.finished = title.finished.max(
            row.title_completed_at
                .filter(|at| year == 0 || year_at(*at) == year),
        );
        title.seconds += seconds;
        title.sessions += 1;
        title.rewatches += usize::from(completed.is_some() && row.rewatch);
        for (month, seconds) in &row.months {
            if (year == 0 || month.starts_with(&format!("{year:04}-")))
                && let Some(month) = month.get(5..).and_then(|month| month.parse::<usize>().ok())
                && (1..=12).contains(&month)
            {
                summary.months[month - 1] += seconds;
            }
        }
    }
    summary
        .sessions
        .sort_by_key(|row| std::cmp::Reverse(row.started_at));
    for (key, title) in &mut titles {
        title.first = first_dates[key];
    }
    summary.titles = titles.into_values().collect();
    summary.titles.sort_by(|a, b| {
        b.seconds
            .total_cmp(&a.seconds)
            .then_with(|| a.title.cmp(&b.title))
    });
    summary.active_days = days.len();
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(
        id: &str,
        title: &str,
        at: u64,
        seconds: f64,
        completed: bool,
        rewatch: bool,
    ) -> ViewingSession {
        ViewingSession {
            id: id.into(),
            media_type: "series".into(),
            title_id: title.into(),
            episode_id: "episode".into(),
            title: title.into(),
            episode: "Episode 1".into(),
            started_at: at,
            updated_at: at,
            ended_at: Some(at),
            watched_seconds: seconds,
            months: BTreeMap::from([(month_at(at), seconds)]),
            days: BTreeMap::from([(at / 86400, seconds)]),
            completed_at: completed.then_some(at),
            title_completed_at: completed.then_some(at),
            rewatch,
            replay: None,
            viewing_run_start: false,
            utc_offset_minutes: None,
            hours: BTreeMap::new(),
            genres: Vec::new(),
            poster_url: String::new(),
        }
    }

    #[test]
    fn records_from_before_the_added_fields_still_load_and_validate() {
        let old = serde_json::json!({
            "id": "old", "media_type": "movie", "title_id": "film", "episode_id": "film",
            "title": "Film", "episode": "", "started_at": 1767312000u64,
            "updated_at": 1767312000u64, "ended_at": null, "watched_seconds": 60.0,
            "months": {"2026-01": 60.0}, "days": {"20455": 60.0}, "completed_at": null,
            "rewatch": false
        })
        .to_string();
        assert_eq!(
            validate_session(&format!("{PREFIX}old"), &old).unwrap(),
            "old"
        );
        let row: ViewingSession = serde_json::from_str(&old).unwrap();
        assert!(row.utc_offset_minutes.is_none() && row.genres.is_empty());
        assert_eq!(row.day_seconds(), [(20455, 60.0)]);
        // A record that knows none of it does not write empty fields either.
        let raw = serde_json::to_string(&row).unwrap();
        for field in ["utc_offset_minutes", "hours", "genres", "poster_url"] {
            assert!(!raw.contains(field), "{field}: {raw}");
        }
        let mut broken = row;
        broken.hours.insert(20455 * 24, -1.0);
        assert!(
            validate_session(
                &format!("{PREFIX}old"),
                &serde_json::to_string(&broken).unwrap()
            )
            .is_err()
        );
    }

    #[test]
    fn days_follow_the_device_clock_and_ignore_unusable_values() {
        // 23:30 UTC on 1 January is already 2 January two hours further east.
        let at = 20454 * 86400 + 23 * 3600 + 1800;
        let mut row = session("local", "Film", at, 60.0, false, false);
        row.utc_offset_minutes = Some(120);
        row.hours = BTreeMap::from([(local_clock(at, 120) / 3600, 60.0)]);
        assert_eq!(row.day_seconds(), [(20455, 60.0)]);
        assert_eq!(row.clock(at) / 3600 % 24, 1);
        // Without an hour record the days stay UTC, and so does the clock.
        row.hours.clear();
        assert_eq!(row.day_seconds(), [(20454, 60.0)]);
        assert_eq!(row.clock(at) / 3600 % 24, 23);
        row.days.insert(20456, f64::NAN);
        row.days.insert(20457, 0.0);
        assert_eq!(row.day_seconds(), [(20454, 60.0)]);
        assert_eq!(local_clock(100, i32::MIN), 0);
    }

    #[test]
    fn a_session_continued_by_an_older_version_falls_back_to_utc_days() {
        let at = 20454 * 86400 + 23 * 3600 + 1800;
        let mut row = session("same", "Film", at, 60.0, false, false);
        row.ended_at = None;
        row.utc_offset_minutes = Some(120);
        row.hours = BTreeMap::from([(local_clock(at, 120) / 3600, 60.0)]);
        row.genres = vec!["Drama".into()];
        row.poster_url = "https://example.invalid/p.jpg".into();
        let ours = serde_json::to_string(&row).unwrap();
        // The older version knows none of the fields and writes its own copy.
        let mut theirs: serde_json::Value = serde_json::from_str(&ours).unwrap();
        for field in ["utc_offset_minutes", "hours", "genres", "poster_url"] {
            theirs.as_object_mut().unwrap().remove(field);
        }
        theirs["watched_seconds"] = 150.0.into();
        theirs["days"] = serde_json::json!({"20454": 60.0, "20455": 90.0});
        let theirs = theirs.to_string();
        let key = format!("{PREFIX}same");
        assert!(validate_session(&key, &theirs).is_ok());
        assert!(session_can_replace(&ours, &theirs).unwrap());
        assert!(!session_can_replace(&theirs, &ours).unwrap());
        for (raw, kept) in [
            // Saved as it is, and saved the way the sync store does it.
            (theirs.clone(), false),
            (nova_sync::preserve_unknown(Some(&ours), &theirs), true),
        ] {
            assert!(validate_session(&key, &raw).is_ok());
            let row: ViewingSession = serde_json::from_str(&raw).unwrap();
            assert_eq!(!row.genres.is_empty(), kept);
            assert_eq!(row.day_seconds(), [(20454, 60.0), (20455, 90.0)]);
            assert_eq!(row.clock(at), at, "partial hours never move the days");
        }
    }

    #[test]
    fn observed_playback_records_its_own_hours_and_offset() {
        let mut tracker = JournalTracker {
            loaded: true,
            ..Default::default()
        };
        let media = nova_playback_api::MediaIdentity {
            media_type: "movie".into(),
            title_id: "film".into(),
            episode_id: "film".into(),
            title: "Film".into(),
            episode: String::new(),
        };
        let owner = profiles::ProfileStore::capture();
        tracker.observe(media.clone(), owner.clone(), 10.0, 600.0, true, 1.0);
        tracker.active.as_mut().unwrap().last_tick = Instant::now() - Duration::from_secs(1);
        tracker.active.as_mut().unwrap().saved_seconds = 0.0;
        tracker.observe(media, owner, 11.0, 600.0, true, 1.0);
        let row = &tracker.active.as_ref().unwrap().row;
        assert!(row.watched_seconds > 0.0);
        assert!(row.has_local_days());
        let day = row.day_seconds()[0].0;
        assert!((calendar::calendar_today_days() - day).abs() <= 1);
        assert_eq!(
            title_facts(
                &["Drama".into(), " Drama ".into(), "".into(), "Crime".into()],
                "file:///p.jpg"
            ),
            (vec!["Drama".to_string(), "Crime".into()], String::new())
        );
    }

    #[test]
    fn ordered_stop_preview_leaves_live_journal_until_matching_durable_receipt() {
        let owner = profiles::ProfileStore::capture();
        let now = Instant::now();
        let mut row = session("original", "Show", 20, 45.0, false, false);
        row.ended_at = None;
        let active = |row: ViewingSession| ActiveSession {
            row,
            owner: owner.clone(),
            last_tick: now,
            last_position: 45.0,
            was_playing: false,
            completion_eligible: false,
            history_known: true,
            started_position: 0.0,
            media_duration: 600.0,
            saved_seconds: 45.0,
            facts_requested: false,
        };
        let mut tracker = JournalTracker {
            loaded: true,
            active: Some(active(row.clone())),
            rows: BTreeMap::from([(row.id.clone(), row)]),
            ..Default::default()
        };
        let (_, captured) = tracker.preview_finish(90).unwrap();
        assert!(tracker.active.as_ref().unwrap().row.ended_at.is_none());
        assert!(tracker.rows["original"].ended_at.is_none());
        tracker.accept_finished(&captured);
        assert!(tracker.active.is_none());
        assert_eq!(tracker.rows["original"].ended_at, Some(90));
        tracker.active = Some(active(session(
            "replacement",
            "Other",
            100,
            1.0,
            false,
            false,
        )));
        tracker.accept_finished(&captured);
        assert_eq!(
            tracker.active.as_ref().unwrap().row.id,
            "replacement",
            "an old receipt cannot retire a new viewing session"
        );
    }

    #[test]
    fn last_time_late_open_then_restart_or_recovered_history_cannot_leak_a_prior_run() {
        let media = nova_playback_api::MediaIdentity {
            media_type: "series".into(),
            title_id: "Show".into(),
            episode_id: "show:1:1".into(),
            ..Default::default()
        };
        for recovered in [false, true] {
            let mut first = session("prior-first", "Show", 20, 600.0, true, true);
            first.episode_id = "show:1:1".into();
            first.viewing_run_start = true;
            let mut later = session("prior-later", "Show", 30, 600.0, true, true);
            later.episode_id = "show:1:9".into();
            let mut tracker = JournalTracker {
                loaded: true,
                rows: BTreeMap::from([(first.id.clone(), first), (later.id.clone(), later)]),
                ..Default::default()
            };
            tracker.observe(
                media.clone(),
                profiles::ProfileStore::capture(),
                590.0,
                600.0,
                true,
                1.0,
            );
            assert!(!tracker.active.as_ref().unwrap().row.rewatch);
            if recovered {
                let active = tracker.active.as_mut().unwrap();
                active.history_known = false;
                active.started_position = 0.0;
                tracker.reconcile_active_history();
            } else {
                tracker.observe(
                    media.clone(),
                    profiles::ProfileStore::capture(),
                    0.0,
                    600.0,
                    true,
                    1.0,
                );
            }
            let active = tracker.active.as_mut().unwrap();
            assert!(active.row.rewatch);
            assert!(active.row.viewing_run_start);
            active.last_position = 0.0;
            active.last_tick = Instant::now() - Duration::from_secs(1);
            active.was_playing = true;
            active.saved_seconds = 0.0;
            tracker.observe(
                media.clone(),
                profiles::ProfileStore::capture(),
                1.0,
                600.0,
                true,
                1.0,
            );
            let facts = project_last_time(tracker.rows.values().collect(), false, Some(now_secs()));
            assert!(
                facts.completed.is_none(),
                "a partial restarted run must not disclose an old later episode; recovered={recovered}"
            );
        }
    }

    #[test]
    fn last_time_date_uses_playback_days_instead_of_later_stop_or_invalid_allocations() {
        let mut row = session("paused", "Show", 100 * 86400 + 100, 30.0, false, false);
        row.updated_at = 102 * 86400;
        assert_eq!(last_playback_date(&row, 102 * 86400), Some(100 * 86400));
        row.days.insert(101, 20.0);
        row.days.insert(102, f64::NAN);
        row.days.insert(103, 10.0);
        row.days.insert(99, 40.0);
        assert_eq!(last_playback_date(&row, 102 * 86400), Some(101 * 86400));
        row.days.clear();
        assert_eq!(
            last_playback_date(&row, 102 * 86400),
            None,
            "a Stop timestamp cannot invent a playback date"
        );
        row.completed_at = Some(101 * 86400 + 200);
        assert_eq!(last_playback_date(&row, 102 * 86400), Some(101 * 86400));
        row.completed_at = Some(103 * 86400);
        assert_eq!(last_playback_date(&row, 102 * 86400), None);
    }

    #[test]
    fn last_time_uses_latest_completion_chronology_and_excludes_unknown_rewatch_runs() {
        let mut higher = session("higher", "Show", 10, 600.0, true, false);
        higher.episode_id = "show:1:9".into();
        let mut later = session("later", "Show", 20, 600.0, true, false);
        later.episode_id = "show:1:2".into();
        let mut partial = session("partial", "Show", 30, 100.0, false, false);
        partial.episode_id = "show:1:3".into();
        let facts = project_last_time(vec![&higher, &partial, &later], false, Some(30));
        assert_eq!(facts.last_at, Some(30));
        assert_eq!(facts.completed.unwrap().episode_id, "show:1:2");
        partial.rewatch = true;
        assert!(
            project_last_time(vec![&higher, &later, &partial], false, Some(30))
                .completed
                .is_none(),
            "unknown historical rewatch must not leak an old run's synopsis"
        );
        partial.viewing_run_start = true;
        assert!(
            project_last_time(vec![&higher, &later, &partial], false, Some(30))
                .completed
                .is_none()
        );
        let mut new_run = session("new-run", "Show", 40, 600.0, true, true);
        new_run.episode_id = "show:1:1".into();
        let facts = project_last_time(vec![&higher, &later, &partial, &new_run], false, Some(40));
        assert_eq!(facts.completed.unwrap().episode_id, "show:1:1");
        assert!(
            project_last_time(vec![&new_run], true, Some(40))
                .completed
                .is_none(),
            "unreadable rows may hide a later run"
        );
    }

    #[test]
    fn last_time_rewatch_successors_share_a_run_but_a_second_restart_starts_another() {
        let mut first = session("first", "Show", 20, 600.0, true, true);
        first.episode_id = "show:1:1".into();
        first.viewing_run_start = true;
        let mut media = nova_playback_api::MediaIdentity {
            media_type: "series".into(),
            title_id: "Show".into(),
            episode_id: "show:1:2".into(),
            ..Default::default()
        };
        assert!(!starts_viewing_run([&first].into_iter(), &media));
        media.episode_id = first.episode_id.clone();
        assert!(starts_viewing_run([&first].into_iter(), &media));
        first.completed_at = None;
        assert!(
            !starts_viewing_run([&first].into_iter(), &media),
            "resuming an unfinished episode is the same run"
        );
    }

    #[test]
    fn failed_initial_scan_retries_and_merges_history_with_sessions_observed_during_failure() {
        let now = Instant::now();
        let mut tracker = JournalTracker::default();
        tracker.try_load(now, || Err(()));
        assert!(!tracker.loaded);
        assert!(tracker.error);
        let mut observed = session("new", "Show", 20, 45.0, false, false);
        observed.ended_at = None;
        tracker.rows.insert(observed.id.clone(), observed.clone());
        tracker.try_load(now + Duration::from_secs(1), || {
            panic!("failed reads must back off between playback ticks")
        });
        let old = session("old", "Show", 10, 600.0, true, false);
        let stale_checkpoint = session("new", "Show", 20, 15.0, false, false);
        tracker.try_load(now + LOAD_RETRY_DELAY, || {
            Ok((
                BTreeMap::from([
                    (old.id.clone(), old),
                    (stale_checkpoint.id.clone(), stale_checkpoint),
                ]),
                false,
            ))
        });
        assert!(tracker.loaded);
        assert!(!tracker.error);
        assert_eq!(tracker.rows.len(), 2);
        assert_eq!(tracker.rows["new"].watched_seconds, 45.0);
        assert!(tracker.rows["new"].ended_at.is_none());
        assert!(tracker.rows["old"].completed_at.is_some());
        let media = nova_playback_api::MediaIdentity {
            media_type: "series".into(),
            title_id: "Show".into(),
            episode_id: "episode".into(),
            title: "Show".into(),
            episode: "Episode 1".into(),
        };
        assert_eq!(
            rewatch_state(tracker.rows.values(), &media, 0.0, 600.0),
            (true, true)
        );
        tracker.try_load(now + LOAD_RETRY_DELAY, || {
            panic!("successful scans stay loaded")
        });
    }

    #[test]
    fn recovered_history_immediately_reclassifies_active_session_from_original_start_position() {
        let now = Instant::now();
        for (started_position, expected_rewatch) in [(0.0, true), (590.0, false)] {
            let mut tracker = JournalTracker::default();
            tracker.try_load(now, || Err(()));
            let mut observed = session("new", "Show", 20, 45.0, false, false);
            observed.ended_at = None;
            tracker.rows.insert(observed.id.clone(), observed.clone());
            tracker.active = Some(ActiveSession {
                row: observed,
                owner: profiles::ProfileStore::capture(),
                last_tick: now,
                // Playback has moved beyond the restart threshold by recovery.
                last_position: 300.0,
                was_playing: false,
                completion_eligible: false,
                history_known: false,
                started_position,
                media_duration: 600.0,
                saved_seconds: 30.0,
                facts_requested: false,
            });
            let old = session("old", "Show", 10, 600.0, true, false);
            tracker.try_load(now + LOAD_RETRY_DELAY, || {
                Ok((BTreeMap::from([(old.id.clone(), old)]), false))
            });
            let active = tracker.active.as_ref().unwrap();
            assert!(active.history_known);
            assert_eq!(active.row.rewatch, expected_rewatch);
            assert_eq!(active.completion_eligible, expected_rewatch);
            assert_eq!(active.row.watched_seconds, 45.0);
            assert_eq!(active.last_position, 300.0);
            assert_eq!(active.saved_seconds, 30.0);
            assert_eq!(tracker.rows["new"].rewatch, expected_rewatch);
            assert_eq!(tracker.rows["new"].watched_seconds, 45.0);
            assert!(tracker.rows["old"].completed_at.is_some());
        }
    }

    #[test]
    fn seeks_pauses_stalls_and_background_gaps_do_not_inflate_watch_time() {
        assert_eq!(watched_interval(1.0, 10.0, 11.0, true, 1.0), 1.0);
        assert_eq!(watched_interval(0.25, 10.0, 11.0, true, 1.0), 0.0);
        assert_eq!(watched_interval(1.0, 10.0, 10.5, true, 0.5), 1.0);
        assert_eq!(watched_interval(1.0, 10.0, 12.0, true, 2.0), 1.0);
        assert_eq!(watched_interval(1.0, 10.0, 900.0, true, 1.0), 0.0);
        assert_eq!(watched_interval(1.0, 10.0, 5.0, true, 1.0), 0.0);
        assert_eq!(watched_interval(1.0, 10.0, 10.0, true, 1.0), 0.0);
        assert_eq!(watched_interval(1.0, 10.0, 11.0, false, 1.0), 0.0);
        assert_eq!(watched_interval(60.0, 10.0, 70.0, true, 1.0), 0.0);
        assert_eq!(watched_interval(1.0, 10.0, f64::NAN, true, 1.0), 0.0);
    }

    #[test]
    fn recap_filters_year_and_counts_completed_rewatches_without_historical_progress() {
        let jan = (super::super::home::days_from_civil(2025, 1, 2) * 86400) as u64;
        let next = (super::super::home::days_from_civil(2026, 2, 3) * 86400) as u64;
        let rows = [
            session("a", "Show", jan, 1200.0, true, false),
            session("b", "Show", next, 1500.0, true, true),
            session("c", "Film", next, 300.0, false, false),
        ];
        let yearly = summarize(rows.iter(), 2026);
        assert_eq!(yearly.seconds, 1800.0);
        assert_eq!(yearly.sessions.len(), 2);
        assert_eq!(yearly.titles.len(), 2);
        assert_eq!(yearly.titles[0].first, jan);
        assert_eq!(yearly.completions, 1);
        assert_eq!(yearly.rewatches, 1);
        assert_eq!(yearly.months[1], 1800.0);
        assert_eq!(yearly.active_days, 1);
        let all = summarize(rows.iter(), 0);
        assert_eq!(all.seconds, 3000.0);
        assert_eq!(all.titles[0].first, jan);
        assert_eq!(all.titles[0].finished, Some(next));
        assert_eq!(summarize(rows.iter(), 2024).sessions.len(), 0);
    }

    #[test]
    fn sessions_crossing_new_year_allocate_time_to_both_recaps_and_round_trip() {
        let at = (super::super::home::days_from_civil(2025, 12, 31) * 86400) as u64;
        let mut row = session("same-id", "Film", at, 120.0, false, false);
        row.days = BTreeMap::from([(at / 86400, 30.0), (at / 86400 + 1, 90.0)]);
        row.months = BTreeMap::from([("2025-12".into(), 30.0), ("2026-01".into(), 90.0)]);
        let restored: ViewingSession =
            serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        assert_eq!(restored.id, "same-id");
        assert_eq!(restored.seconds_in(2025), 30.0);
        assert_eq!(restored.seconds_in(2026), 90.0);
        assert_eq!(restored.seconds_in(0), 120.0);
        assert_eq!(summarize(std::iter::once(&restored), 2026).active_days, 1);
    }

    #[test]
    fn rewatches_require_a_restart_and_survive_resuming_an_unfinished_rewatch() {
        let media = nova_playback_api::MediaIdentity {
            media_type: "series".into(),
            title_id: "Show".into(),
            episode_id: "episode".into(),
            title: "Show".into(),
            episode: "Episode 1".into(),
        };
        let completed = session("original", "Show", 10, 600.0, true, false);
        assert_eq!(
            rewatch_state(std::iter::empty(), &media, 500.0, 600.0),
            (false, true)
        );
        assert_eq!(
            rewatch_state(std::iter::once(&completed), &media, 590.0, 600.0),
            (false, false)
        );
        assert_eq!(
            rewatch_state(std::iter::once(&completed), &media, 0.0, 600.0),
            (true, true)
        );
        let interrupted = session("restarted", "Show", 20, 300.0, false, true);
        assert_eq!(
            rewatch_state([&completed, &interrupted].into_iter(), &media, 400.0, 600.0),
            (true, true)
        );
        let later_completion = session("finished-rewatch", "Show", 30, 300.0, true, true);
        assert_eq!(
            rewatch_state(
                [&completed, &interrupted, &later_completion].into_iter(),
                &media,
                590.0,
                600.0
            ),
            (false, false)
        );
    }

    #[test]
    fn a_finished_episode_dates_the_title_only_when_known_released_episodes_are_complete() {
        let media = nova_playback_api::MediaIdentity {
            media_type: "series".into(),
            title_id: "show".into(),
            episode_id: "e1".into(),
            title: "Show".into(),
            episode: "Episode 1".into(),
        };
        let episodes = [
            Video {
                id: "e1".into(),
                released: Some("2025-01-01".into()),
                ..Default::default()
            },
            Video {
                id: "e2".into(),
                released: Some("2025-01-02".into()),
                ..Default::default()
            },
        ];
        let today = super::super::home::days_from_civil(2026, 1, 1);
        let mut progress = HashMap::new();
        assert!(!completed_title_run(&media, &[], &progress, today, false));
        assert!(!completed_title_run(
            &media, &episodes, &progress, today, false
        ));
        progress.insert(
            progress_map_key("show", "e2"),
            EpisodeProgress {
                series_id: "show".into(),
                episode_id: "e2".into(),
                watched: true,
                ..Default::default()
            },
        );
        assert!(completed_title_run(
            &media, &episodes, &progress, today, false
        ));
        assert!(!completed_title_run(
            &media, &episodes, &progress, today, true
        ));
        let mut unknown = media.clone();
        unknown.episode_id = "unlisted".into();
        assert!(!completed_title_run(
            &unknown, &episodes, &progress, today, false
        ));
        let mut episode_only = session("session", "show", 10, 600.0, true, false);
        episode_only.title_completed_at = None;
        assert_eq!(
            summarize(std::iter::once(&episode_only), 0).titles[0].finished,
            None
        );
        let movie = nova_playback_api::MediaIdentity {
            media_type: "movie".into(),
            title_id: "film".into(),
            episode_id: "film".into(),
            title: "Film".into(),
            episode: String::new(),
        };
        assert!(completed_title_run(
            &movie,
            &[],
            &HashMap::new(),
            today,
            true
        ));
    }

    #[test]
    fn media_types_keep_same_native_id_as_separate_titles() {
        let mut rows = [
            session("a", "id", 1, 30.0, false, false),
            session("b", "id", 2, 40.0, false, false),
        ];
        rows[1].media_type = "movie".into();
        assert_eq!(summarize(rows.iter(), 0).titles.len(), 2);
        assert_ne!(unique_id(), unique_id());
        assert_eq!(text::journal_duration(3723.0), "1:02:03");
        assert_eq!(text::journal_date(0, true), "1970-01-01 00:00 UTC");
    }
}
