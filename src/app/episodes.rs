//! Pure episode/progress helpers: ordering, labels, badges, filters.
use super::*;

/// Map key for one episode's progress entry.
pub(crate) fn progress_map_key(series_id: &str, episode_id: &str) -> String {
    format!("{series_id}\u{1}{episode_id}")
}
/// Validate the date prefix without slicing at untrusted UTF-8 boundaries.
/// Addon timestamps retain their date-prefix behavior.
pub(crate) fn iso_date(iso: &str) -> Option<(i64, i64, i64)> {
    let prefix = iso.trim().as_bytes().get(..10)?;
    if prefix[4] != b'-'
        || prefix[7] != b'-'
        || prefix
            .iter()
            .enumerate()
            .any(|(i, b)| i != 4 && i != 7 && !b.is_ascii_digit())
    {
        return None;
    }
    let number = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0_i64, |n, b| n * 10 + i64::from(b - b'0'))
    };
    let year = number(&prefix[..4]);
    let month = number(&prefix[5..7]);
    let day = number(&prefix[8..10]);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_day = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    (year > 0 && (1..=max_day).contains(&day)).then_some((year, month, day))
}

/// Days since the Unix epoch for a validated Gregorian date prefix.
pub(crate) fn iso_days(iso: &str) -> Option<i64> {
    let (year, month, day) = iso_date(iso)?;
    let previous = year - 1;
    let mut days = (year - 1970) * 365 + previous / 4 - previous / 100 + previous / 400
        - (1969 / 4 - 1969 / 100 + 1969 / 400);
    let mdays = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    days += mdays[(month - 1) as usize] + day - 1;
    if month > 2 && (year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)) {
        days += 1;
    }
    Some(days)
}
/// Today as days since the Unix epoch (like
/// [`Bridge::format_human_date`]).
pub(crate) fn today_days() -> i64 {
    (now_secs() / 86400) as i64
}
/// Whether an episode is considered released: dateless or unparseable
/// dates count as available (only a known future air date holds it back).
/// Bulk mark-watched actions (season / series / up-to-here) skip episodes
/// this returns false for, so unaired episodes never get marked.
pub(crate) fn episode_is_out(v: &Video, today: i64) -> bool {
    v.released
        .as_deref()
        .and_then(iso_days)
        .map(|d| d <= today)
        .unwrap_or(true)
}
/// Whether an episode carries a known air date at all. Surfacing paths
/// (Continue Watching's next-up offer, the library "N left" count, the Home
/// → Upcoming caught-up check) ignore dateless episodes: with no schedule
/// there is nothing to count down to, so they never appear on their own. A
/// manually started dateless episode still resumes wherever progress
/// exists — starting it is the explicit signal the date cannot give.
pub(crate) fn episode_has_air_date(v: &Video) -> bool {
    v.released.as_deref().and_then(iso_days).is_some()
}
/// Fraction watched (`0..1`, 0 when the duration is unknown).
pub(crate) fn progress_fraction(position_secs: f64, duration_secs: f64) -> f32 {
    if duration_secs <= 0.0 || position_secs <= 0.0 {
        return 0.0;
    }
    ((position_secs / duration_secs) as f32).clamp(0.0, 1.0)
}
/// Whether `pos / dur` counts as watched (duration must be known).
pub(crate) fn is_watched_position(pos: f64, dur: f64) -> bool {
    dur > 0.0 && pos > 0.0 && pos / dur >= WATCHED_FRACTION
}
/// Whether a saved position is worth offering as a resume.
pub(crate) fn resumable_position(pos: f64, dur: f64, watched: bool) -> bool {
    !watched && pos >= RESUME_MIN_SECS && (dur <= 0.0 || pos / dur < WATCHED_FRACTION)
}
/// Library badge for one series: `""` when nothing to report, otherwise
/// `"▶ Resume <label>"`, `"N left"` and/or `"M unaired"`. A fully watched
/// series reports nothing here: its card carries a Completed status pill
/// and a full watched/total rail. `episodes` are the known videos of the series (episode-cache
/// order); unknown totals fall back to resume-only badges. Released and
/// unaired episodes are tallied separately: a dated-complete series reads
/// "Caught up" (plus " · 2 unaired" when episodes are still to come), while
/// a fully watched one stays silent — its status and rail carry it.
/// Retained as a test oracle: Library cards now show [`library_card_fact`].
#[cfg(test)]
pub(crate) fn library_badge_for(
    series_id: &str,
    episodes: &[Video],
    map: &HashMap<String, EpisodeProgress>,
) -> String {
    let badge = library_badge_in_scope(series_id, episodes, map);
    let policy = nova_config::progress::active_progress_policy(series_id);
    // Released specials still to watch: a show watched including its extras
    // has nothing left to point at, and unaired ones cannot be played yet.
    let today = today_days();
    let specials = episodes
        .iter()
        .filter(|v| v.season == Some(0) && episode_is_out(v, today))
        .filter(|v| {
            !map.get(&progress_map_key(series_id, &v.id))
                .is_some_and(|p| p.watched)
        })
        .count();
    // Extras become useful after the main show is caught up. Keep fresh and
    // partly watched cards focused on their regular-episode progress.
    if !policy.include_specials
        && specials > 0
        && available_completed(series_id, episodes, map, today)
    {
        if badge.is_empty() {
            text::specials(specials)
        } else {
            format!("{badge} · {}", text::specials(specials))
        }
    } else {
        badge
    }
}

/// One fact under a Library poster, `(short, long, fit)`: the grid shows the
/// short form in place of the year/type line, list rows the sentence, and a
/// grid card too narrow for the short form shows `fit` when it is not empty
/// ("9 new" for "9 new · 1 unaired"). In
/// order: a resume point, unwatched new episodes (only while the card's
/// status says so), then the next air date. A series with episodes out that
/// was never started, by its progress or its status (`started`), has no air
/// date: the first episode is already waiting. Empty when none applies.
pub(crate) fn library_card_fact(
    series_id: &str,
    episodes: &[Video],
    map: &HashMap<String, EpisodeProgress>,
    is_movie: bool,
    new_episodes: bool,
    started: bool,
) -> (String, String, String) {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let spoilers = active_cache_settings().spoiler_protection;
    let mut resume: Option<(&EpisodeProgress, Option<&Video>)> = None;
    for p in map.values().filter(|p| p.series_id == series_id) {
        if !resumable_position(p.position_secs, p.duration_secs, p.watched) {
            continue;
        }
        let video = episodes.iter().find(|v| v.id == p.episode_id);
        if !episodes.is_empty() && video.is_none() {
            continue;
        }
        if !policy.includes(&p.episode_id, video.and_then(|v| v.season)) {
            continue;
        }
        if resume.is_none_or(|(best, _)| p.updated_at_secs > best.updated_at_secs) {
            resume = Some((p, video));
        }
    }
    if let Some((p, video)) = resume {
        let minutes = (p.duration_secs > 0.0)
            .then(|| ((p.duration_secs - p.position_secs).max(0.0) / 60.0).ceil() as u64);
        let (short, long) = match video {
            _ if is_movie => (String::new(), String::new()),
            Some(v) => (
                episode_se_label(v),
                if spoilers {
                    episode_se_label(v)
                } else {
                    episode_context_label(v)
                },
            ),
            None => {
                let label = episode_context_label_for(&p.episode_id, episodes).unwrap_or_default();
                (label.clone(), label)
            }
        };
        let short = if short.is_empty() {
            text::card_resume("", minutes, false)
        } else {
            text::card_resume(&short, None, false)
        };
        return (
            short,
            text::card_resume(&long, minutes, true),
            String::new(),
        );
    }
    if is_movie || episodes.is_empty() {
        return Default::default();
    }
    let today = today_days();
    let mut unwatched = 0usize;
    let mut unaired = 0usize;
    let mut next_air: Option<i64> = None;
    for v in episodes {
        if !policy.includes(&v.id, v.season) {
            continue;
        }
        let Some(day) = v.released.as_deref().and_then(iso_days) else {
            continue;
        };
        if day > today {
            unaired += 1;
            next_air = Some(next_air.map_or(day, |best| best.min(day)));
        } else if !map
            .get(&progress_map_key(series_id, &v.id))
            .is_some_and(|p| p.watched)
        {
            unwatched += 1;
        }
    }
    if new_episodes && unwatched > 0 {
        // Episodes still to come ride along ("3 new · 2 unaired"), as the
        // old "N left" badge did.
        let suffix = if unaired > 0 {
            text::unaired(unaired, true)
        } else {
            String::new()
        };
        let short = text::card_new(unwatched, false);
        let fit = if suffix.is_empty() {
            String::new()
        } else {
            short.clone()
        };
        return (
            format!("{short}{suffix}"),
            format!("{}{suffix}", text::card_new(unwatched, true)),
            fit,
        );
    }
    let started = started
        || map
            .values()
            .any(|p| p.series_id == series_id && (p.watched || p.position_secs > 0.0));
    if let Some(day) = next_air.filter(|_| started || unwatched == 0) {
        let (year, month, date) = super::home::civil_from_days(day);
        let (this_year, _, _) = super::home::civil_from_days(today);
        let weekday = super::home::weekday_monday0(day);
        let diff = day - today;
        return (
            text::card_airs(diff, weekday, date, month, year, this_year, false),
            text::card_airs(diff, weekday, date, month, year, this_year, true),
            String::new(),
        );
    }
    Default::default()
}

#[cfg(test)]
fn library_badge_in_scope(
    series_id: &str,
    episodes: &[Video],
    map: &HashMap<String, EpisodeProgress>,
) -> String {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let safe_label = |v: &Video| {
        if active_cache_settings().spoiler_protection {
            episode_se_label(v)
        } else {
            episode_context_label(v)
        }
    };
    let is_ours = |p: &EpisodeProgress| p.series_id == series_id;
    if episodes.is_empty() {
        // No episode list: report a resume point when one exists.
        let mut best: Option<&EpisodeProgress> = None;
        for p in map.values().filter(|p| is_ours(p)) {
            if !policy.includes(&p.episode_id, None) {
                continue;
            }
            if p.watched {
                continue;
            }
            if !resumable_position(p.position_secs, p.duration_secs, p.watched) {
                continue;
            }
            if best
                .map(|b| p.updated_at_secs > b.updated_at_secs)
                .unwrap_or(true)
            {
                best = Some(p);
            }
        }
        return match best {
            Some(p) => format!(
                "{} {}",
                text::tr("▶ Resume"),
                episode_context_label_for(&p.episode_id, episodes).unwrap_or_default()
            )
            .trim()
            .to_string(),
            None => String::new(),
        };
    }
    let mut watched_count = 0usize;
    let mut resume: Option<(&Video, &EpisodeProgress)> = None;
    // Released and unaired episodes are tallied separately so a series with
    // episodes still to come can feed Home → Upcoming.
    let today = today_days();
    let mut unaired = 0usize;
    // Dated, released episodes only: dateless ones carry no schedule, so
    // they feed neither total nor count (a started one can still win the
    // resume slot below — that progress is explicit, not automatic).
    let mut aired_total = 0usize;
    for v in episodes {
        if !policy.includes(&v.id, v.season) {
            continue;
        }
        if !episode_is_out(v, today) {
            unaired += 1;
            continue;
        }
        let dated = episode_has_air_date(v);
        if dated {
            aired_total += 1;
        }
        match map.get(&progress_map_key(series_id, &v.id)) {
            Some(p) if p.watched => {
                if dated {
                    watched_count += 1;
                }
            }
            Some(p)
                if resumable_position(p.position_secs, p.duration_secs, p.watched)
                    && resume
                        .map(|(_, cur)| p.updated_at_secs > cur.updated_at_secs)
                        .unwrap_or(true) =>
            {
                resume = Some((v, p));
            }
            _ => {}
        }
    }
    let unaired_suffix = || {
        if unaired > 0 {
            text::unaired(unaired, true)
        } else {
            String::new()
        }
    };
    if aired_total == 0 {
        // Nothing dated released yet: a resume in progress still wins (the
        // user is mid-episode and "▶ Resume" beats silence), otherwise only
        // worth a badge when unaired episodes are known.
        if let Some((v, _)) = resume {
            return format!(
                "{} {}{}",
                text::tr("▶ Resume"),
                safe_label(v),
                unaired_suffix()
            );
        }
        return if unaired > 0 {
            text::unaired(unaired, false)
        } else {
            String::new()
        };
    }
    if watched_count >= aired_total {
        // Everything dated is seen — but a resume in progress still wins:
        // the user is mid-episode (possibly a dateless one), and "▶ Resume"
        // is more useful than silence. Otherwise a fully seen series carries
        // a Completed status pill and full progress rail, so the badge stays
        // empty. A dated-complete series that
        // is not fully seen — episodes still to come (unaired), or an
        // unwatched dateless episode pending — still names the wait.
        if let Some((v, _)) = resume {
            return format!(
                "{} {}{}",
                text::tr("▶ Resume"),
                safe_label(v),
                unaired_suffix()
            );
        }
        return if unaired > 0 || !series_fully_watched(series_id, episodes, map) {
            format!("{}{}", text::tr("Caught up"), unaired_suffix())
        } else {
            String::new()
        };
    }
    if let Some((v, _)) = resume {
        return format!(
            "{} {}{}",
            text::tr("▶ Resume"),
            safe_label(v),
            unaired_suffix()
        );
    }
    let left = aired_total - watched_count;
    // Only claim "N left" when something was actually watched; a fresh
    // series shows no badge instead of noise.
    if watched_count > 0 {
        format!("{}{}", text::left(left), unaired_suffix())
    } else {
        String::new()
    }
}
/// The next episode to offer after the user finishes one: the first dated,
/// released (see [`episode_is_out`]), not-yet-watched episode in canonical
/// season/episode order (extras last). Dateless episodes are skipped — with
/// no air date there is nothing to count down to, so they never surface on
/// their own (a manually started one still resumes). `None` when every
/// dated, released episode is watched — an unaired tail is Home → Upcoming's
/// job, not Continue Watching's. Used to surface the "next in line, not
/// started yet" card.
pub(crate) fn next_episode_to_watch<'a>(
    series_id: &str,
    episodes: &'a [Video],
    map: &HashMap<String, EpisodeProgress>,
) -> Option<&'a Video> {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let today = today_days();
    for season in ordered_seasons(episodes) {
        for v in season_episodes(episodes, season) {
            if !policy.includes(&v.id, v.season) {
                continue;
            }
            if !episode_is_out(v, today) {
                continue;
            }
            if !episode_has_air_date(v) {
                continue;
            }
            let watched = map
                .get(&progress_map_key(series_id, &v.id))
                .is_some_and(|p| p.watched);
            if !watched {
                return Some(v);
            }
        }
    }
    None
}
/// The primary detail action resumes the latest unfinished episode before
/// offering the next released one. Explicit progress also permits dateless
/// episodes; a future air date still prevents an automatic offer.
pub(crate) fn watch_now_episode<'a>(
    series_id: &str,
    episodes: &'a [Video],
    map: &HashMap<String, EpisodeProgress>,
) -> Option<&'a Video> {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let today = today_days();
    episodes
        .iter()
        .filter(|v| {
            v.season.is_some() && episode_is_out(v, today) && policy.includes(&v.id, v.season)
        })
        .filter_map(|v| {
            let p = map.get(&progress_map_key(series_id, &v.id))?;
            resumable_position(p.position_secs, p.duration_secs, p.watched).then_some((v, p))
        })
        .max_by_key(|(v, p)| (p.updated_at_secs, v.id.as_str()))
        .map(|(v, _)| v)
        .or_else(|| next_episode_to_watch(series_id, episodes, map))
}

/// Shared caption for Detail and Home's featured action. Sparse catalog
/// metadata can omit the episode suffix until its episode cache is hydrated.
pub(crate) fn watch_action_label(
    series_id: &str,
    episodes: Option<&[Video]>,
    map: &HashMap<String, EpisodeProgress>,
) -> String {
    let prefix = format!("{series_id}\u{1}");
    let policy = nova_config::progress::active_progress_policy(series_id);
    let continuing = map.iter().any(|(key, progress)| {
        key.starts_with(&prefix)
            && policy.includes(
                &progress.episode_id,
                episodes
                    .and_then(|rows| rows.iter().find(|v| v.id == progress.episode_id))
                    .and_then(|v| v.season),
            )
            && (progress.watched || progress.position_secs > 0.0 || progress.play_count > 0)
    });
    let target = episodes.and_then(|videos| watch_now_episode(series_id, videos, map));
    if target.is_none() && episodes.is_some() {
        return text::tr("Choose an episode").into();
    }
    let episode = target.map(episode_se_label).unwrap_or_default();
    text::watch_action(&episode, continuing)
}

/// Split a series' episode list for the Home → Upcoming caught-up check:
/// future (index, air days) pairs plus available / available-watched tallies.
/// Dateless episodes are skipped entirely (unknown schedule — they neither
/// join the unaired tail nor hold back the caught-up check; only a manual
/// start surfaces them, through Continue Watching's resume).
pub(crate) fn upcoming_tally(
    series_id: &str,
    episodes: &[Video],
    is_watched: impl Fn(&Video) -> bool,
    today: i64,
) -> (Vec<(usize, i64)>, usize, usize) {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let mut future: Vec<(usize, i64)> = Vec::new();
    let mut available = 0usize;
    let mut available_watched = 0usize;
    for (i, v) in episodes.iter().enumerate() {
        if !policy.includes(&v.id, v.season) {
            continue;
        }
        let Some(days) = v.released.as_deref().and_then(iso_days) else {
            continue;
        };
        if days > today {
            future.push((i, days));
            continue;
        }
        available += 1;
        if is_watched(v) {
            available_watched += 1;
        }
    }
    (future, available, available_watched)
}
/// Whether every known in-scope episode is watched, including future and dateless
/// episodes. Used for dateless-only completion; the Completed bucket and
/// library bulk-action toggle otherwise use currently available episodes.
pub(crate) fn series_fully_watched(
    series_id: &str,
    episodes: &[Video],
    map: &HashMap<String, EpisodeProgress>,
) -> bool {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let mut included = episodes
        .iter()
        .filter(|v| policy.includes(&v.id, v.season))
        .peekable();
    included.peek().is_some()
        && included.all(|v| {
            map.get(&progress_map_key(series_id, &v.id))
                .is_some_and(|p| p.watched)
        })
}
/// Card progress uses the known in-scope episode list, including dateless
/// episodes and announced future episodes. Specials follow the effective
/// global/title preference. Partial playback does
/// not count as a watched episode; stale progress outside this list does not
/// inflate the numerator. Unknown totals stay hidden until metadata arrives.
pub(crate) fn library_episode_counts(
    series_id: &str,
    episodes: &[Video],
    map: &HashMap<String, EpisodeProgress>,
) -> (i32, i32) {
    let policy = nova_config::progress::active_progress_policy(series_id);
    let ids: HashSet<&str> = episodes
        .iter()
        .filter(|v| policy.includes(&v.id, v.season))
        .map(|v| v.id.as_str())
        .collect();
    let watched = ids
        .iter()
        .filter(|id| {
            map.get(&progress_map_key(series_id, id))
                .is_some_and(|p| p.watched)
        })
        .count();
    (watched as i32, ids.len() as i32)
}
/// Progress-only fallback for entries without an activity checkpoint.
/// Completed means all available episodes watched; future episodes do not
/// reopen the show. Returning shows use `activity_bucket` instead.
#[cfg(test)]
pub(crate) fn auto_bucket(
    series_id: &str,
    episodes: &[Video],
    map: &HashMap<String, EpisodeProgress>,
) -> &'static str {
    activity_bucket(series_id, episodes, map, None, today_days())
}
pub(crate) fn episode_context_label_for(episode_id: &str, episodes: &[Video]) -> Option<String> {
    episodes
        .iter()
        .find(|v| v.id == episode_id)
        .map(episode_context_label)
}
/// Distinct seasons of `videos` in display order: numbered seasons (`>= 1`)
/// ascending first, then the season-0 extras/specials group last.
pub(crate) fn ordered_seasons(videos: &[Video]) -> Vec<u32> {
    let mut seasons: Vec<u32> = Vec::new();
    for v in videos {
        if let Some(s) = v.season
            && !seasons.contains(&s)
        {
            seasons.push(s);
        }
    }
    seasons.sort_unstable();
    if let Some(pos) = seasons.iter().position(|&s| s == 0) {
        let extras = seasons.remove(pos);
        seasons.push(extras);
    }
    seasons
}
/// The videos of one season, ordered by episode number (missing numbers
/// last, insertion order preserved for ties).
pub(crate) fn season_episodes(videos: &[Video], season: u32) -> Vec<&Video> {
    let mut episodes: Vec<&Video> = videos.iter().filter(|v| v.season == Some(season)).collect();
    episodes.sort_by_key(|v| v.episode_number().unwrap_or(u32::MAX));
    episodes
}
/// Whether an episode matches the detail-page filter box (case-insensitive
/// match against the row label, overview and episode number; empty filter
/// matches everything).
pub(crate) fn episode_matches_filter(v: &Video, filter: &str) -> bool {
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    if v.episode_number()
        .map(|n| {
            n.to_string() == needle || format!("ep {n}") == needle || format!("e{n}") == needle
        })
        .unwrap_or(false)
    {
        return true;
    }
    let haystacks = [
        episode_row_label(v).to_lowercase(),
        v.overview.clone().unwrap_or_default().to_lowercase(),
    ];
    haystacks.iter().any(|h| h.contains(&needle))
}
/// Display label for a season value: season 0 holds extras/specials.
pub(crate) fn season_label(season: u32) -> String {
    text::season_label(season)
}
/// Prefer the season's own backdrop; otherwise use its first episode's
/// thumbnail (episode order, independent of the active episode/filter).
pub(crate) fn season_thumb_url(
    videos: &[Video],
    backdrops: &HashMap<u32, String>,
    season: u32,
) -> Option<String> {
    backdrops
        .get(&season)
        .filter(|url| !url.trim().is_empty())
        .cloned()
        .or_else(|| {
            season_episodes(videos, season)
                .first()
                .and_then(|v| v.thumbnail.clone())
                .filter(|url| !url.trim().is_empty())
        })
}
/// Short badge for an episode card (e.g. "S1 E3"); falls back gracefully
/// when the addon omits season or episode numbers.
pub(crate) fn episode_badge(v: &Video) -> String {
    match (v.season, v.episode_number()) {
        (Some(s), Some(n)) => format!("S{s} E{n}"),
        (None, Some(n)) => format!("E{n}"),
        (Some(s), None) => format!("S{s}"),
        (None, None) => text::tr("EP").to_string(),
    }
}
/// Identifier for an episode without a usable title (e.g. "S1 E3").
/// Shared fallback for the row and context labels below.
pub(crate) fn episode_se_label(v: &Video) -> String {
    match (v.season, v.episode_number()) {
        (Some(s), Some(n)) => format!("S{s} E{n}"),
        (None, Some(n)) => format!("E{n}"),
        (Some(s), None) => format!("S{s}"),
        (None, None) => String::new(),
    }
}
/// Row label for one episode inside a season picker: just the title (the
/// S/E badge on the thumbnail already identifies the episode). Falls back
/// to the S/E identifier when the addon sent no title.
pub(crate) fn episode_row_label(v: &Video) -> String {
    // Collapse interior whitespace (addon titles occasionally contain
    // line breaks): the grid card reserves height per explicit line
    // break even when painting a single elided line.
    let title: String = v.label().split_whitespace().collect::<Vec<_>>().join(" ");
    if !title.is_empty() {
        return title;
    }
    let se = episode_se_label(v);
    if !se.is_empty() {
        return se;
    }
    text::tr("Episode").to_string()
}
/// Episode title for resume labels and download descriptions. Falls back
/// to the S/E identifier when the addon sent no title.
pub(crate) fn episode_context_label(v: &Video) -> String {
    let title = v.label().trim().to_string();
    if !title.is_empty() {
        return title;
    }
    episode_se_label(v)
}

/// The stream selector needs numbering alongside the title because it has
/// no episode thumbnail badge. Keep other episode descriptions unchanged.
pub(crate) fn stream_episode_context_label(v: &Video) -> String {
    text::stream_episode_context(&episode_se_label(v), &episode_context_label(v))
}

/// Keep navigation's combined context and the selector's three-line header
/// in step. Separate fields avoid parsing punctuation inside addon titles.
pub(crate) fn apply_stream_episode_context(app: &AppWindow, video: Option<&Video>) {
    if let Some(video) = video {
        let number = episode_se_label(video);
        let title = episode_context_label(video);
        app.set_episode_context(stream_episode_context_label(video).into());
        app.set_stream_episode_title(if title == number {
            "".into()
        } else {
            title.into()
        });
        app.set_stream_episode_number(number.into());
        // TV Streams' right-hand panel: the episode's synopsis and its still,
        // reusing the thumbnail Detail's episode list already decoded (no
        // extra fetch; a page without it shows the title's backdrop).
        let still = app
            .get_episode_rows()
            .iter()
            .find(|row| row.id.as_str() == video.id && row.has_thumb)
            .map(|row| row.thumb)
            .unwrap_or_default();
        let bridge = app.global::<crate::DetailBridge>();
        bridge.set_stream_episode_overview(
            video
                .overview
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .into(),
        );
        bridge.set_stream_episode_still(still);
    } else {
        app.set_episode_context(SharedString::default());
        app.set_stream_episode_number(SharedString::default());
        app.set_stream_episode_title(SharedString::default());
        clear_stream_episode_panel(app);
    }
}

/// Spoiler-hidden or no episode: the TV Streams panel shows no synopsis/still.
pub(crate) fn clear_stream_episode_panel(app: &AppWindow) {
    let bridge = app.global::<crate::DetailBridge>();
    bridge.set_stream_episode_overview(SharedString::default());
    bridge.set_stream_episode_still(Default::default());
}

#[cfg(test)]
mod date_tests {
    use super::*;

    #[test]
    fn a_card_names_the_next_air_date_only_once_the_series_was_started() {
        let video = |id: &str, offset: i64| {
            let (year, month, day) = super::super::home::civil_from_days(today_days() + offset);
            Video {
                id: id.into(),
                season: Some(1),
                released: Some(format!("{year:04}-{month:02}-{day:02}")),
                ..Video::default()
            }
        };
        let fact = |episodes: &[Video], map: &HashMap<_, _>, started| {
            library_card_fact("show", episodes, map, false, false, started).0
        };
        let airing = [video("one", -8), video("two", -1), video("three", 1)];
        let mut map = HashMap::new();
        assert_eq!(fact(&airing, &map, false), "", "episodes are waiting");
        assert_ne!(fact(&airing, &map, true), "", "its status says started");
        assert_ne!(
            fact(&airing[2..], &map, false),
            "",
            "nothing is out yet, so the date is the news"
        );
        map.insert(
            progress_map_key("show", "one"),
            EpisodeProgress {
                series_id: "show".into(),
                episode_id: "one".into(),
                watched: true,
                ..EpisodeProgress::default()
            },
        );
        assert_ne!(fact(&airing, &map, false), "", "one episode was watched");
    }

    #[test]
    fn date_prefixes_are_safe_and_gregorian() {
        for bad in [
            "2026-💥-01",
            "💥26-01-01",
            "2026/01/01",
            "2026-02-29",
            "1900-02-29",
            "2026-04-31",
            "0000-01-01",
        ] {
            assert_eq!(iso_days(bad), None, "{bad}");
            assert_eq!(Bridge::format_human_date(bad, false), None);
            assert_eq!(Bridge::format_human_date(bad, true), None);
        }
        assert_eq!(iso_days("1970-01-01"), Some(0));
        assert_eq!(iso_days("1969-12-31"), Some(-1));
        assert_eq!(iso_days(" 2000-02-29T12:00:00Z "), iso_days("2000-02-29"));
        assert_eq!(
            iso_days("2000-03-01").unwrap() - iso_days("2000-02-29").unwrap(),
            1
        );
        assert!(Bridge::format_human_date("2000-02-29T12:00:00Z", false).is_some());
    }
}
