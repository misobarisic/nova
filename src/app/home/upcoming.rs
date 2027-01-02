//! Upcoming episodes: the row and its calendar.
use super::*;

pub(super) struct UpcomingRowDraft {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) subtitle: String,
    pub(super) date: String,
    pub(super) episode_title: String,
    pub(super) ep_no: String,
    pub(super) art_url: String,
    pub(super) poster_url: String,
    pub(super) index: usize,
}

impl Bridge {
    /// Rebuild [`Shared::upcoming_list`]: unaired episodes of library
    /// series the user caught up with — every dated, released episode
    /// watched, at least one episode watched at all, and at least one
    /// episode airing in the future. Dateless episodes are invisible to this
    /// check (unknown schedule). Air-date ascending, capped so Home stays
    /// a quick glance.
    pub(in crate::app) fn rebuild_upcoming_list(&self) {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        let groups = self.library_display_groups();
        const UPCOMING_MAX: usize = 20;
        let identities: Vec<HomeLibraryIdentity> = {
            let state = self.shared.lock().unwrap();
            state
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.type_ != "movie"
                        && e.allows_active_viewing()
                        && groups.is_representative(&e.type_, &e.id)
                })
                .map(|(index, e)| HomeLibraryIdentity {
                    index,
                    type_: e.type_.clone(),
                    id: e.id.clone(),
                })
                .collect()
        };
        let today = today_days();
        let mut upcoming: Vec<UpcomingEntry> = Vec::new();
        for identity in identities {
            if !policy
                .as_ref()
                .is_ok_and(|policy| policy.allows(&identity.type_, &identity.id))
            {
                continue;
            }
            let episodes =
                read_episodes_cache_for(&identity.type_, &identity.id).unwrap_or_default();
            let state = self.shared.lock().unwrap();
            let Some(e) = state.entries.get(identity.index).filter(|entry| {
                entry.id == identity.id
                    && entry.type_ == identity.type_
                    && entry.allows_active_viewing()
                    && entry.type_ != "movie"
            }) else {
                continue;
            };
            if episodes.is_empty() {
                continue;
            }
            let is_watched = |v: &Video| {
                state
                    .progress
                    .get(&progress_map_key(&e.id, &v.id))
                    .is_some_and(|p| p.watched)
            };
            if let Some((i, days)) = next_upcoming_episode(&e.id, &episodes, is_watched, today) {
                upcoming.push(UpcomingEntry {
                    series_id: e.id.clone(),
                    type_: e.type_.clone(),
                    episode_id: episodes[i].id.clone(),
                    air_days: days,
                });
            }
        }
        upcoming.sort_by_key(|u| u.air_days);
        upcoming.truncate(UPCOMING_MAX);
        self.shared.lock().unwrap().upcoming_list = upcoming;
    }

    /// Build the Home → Upcoming rows (same joins as Continue Watching,
    /// plus the human air date). `index` positions each row in the full
    /// Upcoming list, so filtered views (the calendar's selected day) still
    /// resolve picks.
    pub(in crate::app) fn current_upcoming_rows(&self) -> Vec<UpcomingRow> {
        self.current_upcoming_rows_for_day(None)
    }

    /// The Upcoming rows airing on one calendar day (epoch days). Same joins
    /// as [`Self::current_upcoming_rows`]; `index` still positions into the
    /// full Upcoming list, so card taps resolve through `upcoming_picked`.
    pub(in crate::app) fn current_upcoming_day_rows(&self, day: i64) -> Vec<UpcomingRow> {
        self.current_upcoming_rows_for_day(Some(day))
    }

    fn current_upcoming_rows_for_day(&self, day: Option<i64>) -> Vec<UpcomingRow> {
        let (list, enabled) = {
            let state = self.shared.lock().unwrap();
            (
                state.upcoming_list.clone(),
                state
                    .cache_settings
                    .home_row_enabled(&HomeRowSource::Upcoming),
            )
        };
        if !enabled {
            return Vec::new();
        }
        let mut drafts = Vec::with_capacity(list.len());
        for (i, u) in list.iter().enumerate() {
            if day.is_some_and(|day| u.air_days != day) {
                continue;
            }
            let episodes = read_episodes_cache_for(&u.type_, &u.series_id).unwrap_or_default();
            let state = self.shared.lock().unwrap();
            if !state
                .cache_settings
                .home_row_enabled(&HomeRowSource::Upcoming)
            {
                return Vec::new();
            }
            let date_relative = state.cache_settings.date_relative;
            let episode_artwork = state.cache_settings.home_episode_artwork;
            let landscape = state.cache_settings.home_landscape_cards;
            if !upcoming_entry_matches_at(&state.upcoming_list, i, u) {
                continue;
            }
            let Some(e) = state
                .entries
                .iter()
                .find(|e| e.id == u.series_id && e.type_ == u.type_)
            else {
                continue;
            };
            let Some(v) = episodes.iter().find(|v| v.id == u.episode_id) else {
                continue;
            };
            let protected = spoiler::hidden(&state, &u.type_, &u.series_id, &u.episode_id);
            let episode_artwork = episode_artwork
                && spoiler::artwork_allowed(&state, &u.type_, &u.series_id, &u.episode_id);
            let subtitle = if protected {
                episode_se_label(v)
            } else {
                format!("{} · {}", episode_badge(v), episode_row_label(v))
            };
            let date = v
                .released
                .as_deref()
                .and_then(|d| Bridge::format_human_date(d, date_relative))
                .unwrap_or_default();
            let art_url = home_shaped_art_url(
                &e.poster_url,
                &e.background_url,
                Some(v),
                episode_artwork,
                landscape,
            );
            drafts.push(UpcomingRowDraft {
                id: u.series_id.clone(),
                title: e.name.clone(),
                subtitle,
                date,
                episode_title: if protected {
                    String::new()
                } else {
                    episode_row_label(v)
                },
                ep_no: episode_badge(v),
                art_url,
                poster_url: e.poster_url.clone(),
                index: i,
            });
        }
        drafts
            .into_iter()
            .map(|d| {
                let (poster, is_loaded) = home_card_image(&d.art_url, &d.poster_url);
                UpcomingRow {
                    id: d.id.into(),
                    title: d.title.into(),
                    subtitle: d.subtitle.into(),
                    date: d.date.into(),
                    episode_title: d.episode_title.into(),
                    ep_no: d.ep_no.into(),
                    art_url: d.art_url.into(),
                    poster,
                    is_loaded,
                    index: d.index as i32,
                }
            })
            .collect()
    }

    /// Main thread: an Upcoming card was picked — open the series detail
    /// page (the episode hasn't aired, so there are no streams to jump
    /// to; the user lands on the episode list).
    pub(in crate::app) fn upcoming_picked(&self, index: usize) {
        let selected = {
            self.shared
                .lock()
                .unwrap()
                .upcoming_list
                .get(index)
                .map(|u| (u.type_.clone(), u.series_id.clone()))
        };
        let Some((type_, series_id)) = selected else {
            return;
        };
        self.episode_home_enter(&type_, &series_id);
    }

    // ---- Upcoming calendar -------------------------------------------
    //
    // The "see all" Upcoming subpage toggles between the episode grid and a
    // month calendar: 42 cells (full weeks, Monday-first) with episode counts,
    // plus the selected day's episodes underneath. The backend owns the month
    // arithmetic and the selection — Slint only renders cells and forwards
    // taps — so the grid never shifts shape and picks resolve through the
    // rows' full-list `index`.

    /// Push the calendar models to the Home page: the 42 month-grid cells,
    /// the month title, the selected day's episode rows, the selected epoch
    /// (-1 when nothing is selected) and the open flag. Cheap (one filter
    /// pass), so every calendar action just mutates [`Shared::upcoming_cal`]
    /// and re-pushes through here.
    pub(in crate::app) fn apply_upcoming_cal_to_ui(&self) {
        let Some(app) = self.app() else { return };
        let (cells, title, epoch, open) = {
            let mut state = self.shared.lock().unwrap();
            heal_upcoming_cal(&mut state);
            let cal = state.upcoming_cal.clone();
            let mut counts: HashMap<i64, usize> = HashMap::new();
            for u in &state.upcoming_list {
                *counts.entry(u.air_days).or_insert(0) += 1;
            }
            // The highlighted "today" is the device's civil day.
            let today = calendar::calendar_today_days();
            let cells = cal_cells(cal.first, &counts, cal.day, today);
            let (year, month, _) = civil_from_days(cal.first);
            (
                cells,
                text::cal_month_title(month, year),
                cal.day.unwrap_or(-1),
                cal.open,
            )
        };
        let day_rows = if epoch >= 0 {
            self.current_upcoming_day_rows(epoch)
        } else {
            Vec::new()
        };
        app.set_home_cal_cells(Rc::new(VecModel::from(cells)).into());
        app.set_home_cal_title(SharedString::from(&title));
        app.set_home_cal_day(Rc::new(VecModel::from(day_rows)).into());
        app.set_home_cal_epoch(epoch as i32);
        app.set_home_cal_open(open);
    }

    /// Main thread: back to the episode grid (button, system back).
    pub(in crate::app) fn upcoming_cal_close(&self) {
        self.shared.lock().unwrap().upcoming_cal.open = false;
        self.apply_upcoming_cal_to_ui();
    }

    /// Main thread: step the visible month (`delta` = ±1). The selection
    /// follows into the new month when it airs anything there, otherwise it
    /// stays put (still valid) while the grid shows the browsed month.
    pub(in crate::app) fn upcoming_cal_month(&self, delta: i32) {
        {
            let mut state = self.shared.lock().unwrap();
            let (year, month, _) = civil_from_days(state.upcoming_cal.first);
            let shifted = (month as i64 - 1) + delta as i64;
            let first = days_from_civil(
                year + shifted.div_euclid(12),
                (shifted.rem_euclid(12) + 1) as u32,
                1,
            );
            state.upcoming_cal.first = first;
            if let Some(day) = state
                .upcoming_list
                .iter()
                .map(|u| u.air_days)
                .filter(|d| month_first(*d) == first)
                .min()
            {
                state.upcoming_cal.day = Some(day);
            }
        }
        self.apply_upcoming_cal_to_ui();
    }

    /// Main thread: pick a calendar day (epoch days). Only days with episodes
    /// stick; the grid only sends those anyway.
    pub(in crate::app) fn upcoming_cal_pick(&self, epoch: i32) {
        {
            let mut state = self.shared.lock().unwrap();
            let day = epoch as i64;
            if state.upcoming_list.iter().any(|u| u.air_days == day) {
                state.upcoming_cal.day = Some(day);
            }
        }
        self.apply_upcoming_cal_to_ui();
    }

    /// Main thread: keyboard Enter on the calendar opens the selected day's
    /// first episode (no-op with no selection).
    pub(in crate::app) fn upcoming_cal_activate(&self) {
        let idx = {
            let state = self.shared.lock().unwrap();
            state
                .upcoming_cal
                .day
                .and_then(|d| state.upcoming_list.iter().position(|u| u.air_days == d))
        };
        if let Some(i) = idx {
            self.upcoming_picked(i);
        }
    }
}

/// Gregorian (year, month 1–12, day) from days since the Unix epoch (Howard
/// Hinnant's `civil_from_days`). Inputs here are real air dates (≥ 1970), so
/// the era division stays non-negative.
pub(in crate::app) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z / 146097;
    let doe = z - era * 146097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Days since the Unix epoch from a Gregorian date (Hinnant's
/// `days_from_civil`). Inverse of [`civil_from_days`].
pub(in crate::app) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = ((month + 9) % 12) as i64; // Mar = 0 … Feb = 11
    let doy = (153 * mp + 2) / 5 + day as i64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// Epoch days of the 1st of `days`' month.
pub(in crate::app) fn month_first(days: i64) -> i64 {
    let (year, month, _) = civil_from_days(days);
    days_from_civil(year, month, 1)
}

/// Weekday of an epoch day, Monday = 0 … Sunday = 6. 1970-01-01 was a
/// Thursday, hence the +3.
pub(in crate::app) fn weekday_monday0(days: i64) -> u32 {
    (days + 3).rem_euclid(7) as u32
}

/// Keep the calendar on live data after the Upcoming list changes: with no
/// episodes the selection clears (the month stays for browsing); a stale
/// selection re-autos to today when it airs something, else the earliest air
/// date, and the month follows. A still-valid selection is left alone —
/// including its month, so browsing another month survives rebuilds.
pub(super) fn heal_upcoming_cal(state: &mut Shared) {
    if state.upcoming_cal.first == 0 {
        state.upcoming_cal.first = month_first(calendar::calendar_today_days());
    }
    let valid = state
        .upcoming_cal
        .day
        .is_some_and(|d| state.upcoming_list.iter().any(|u| u.air_days == d));
    if valid {
        return;
    }
    let today = calendar::calendar_today_days();
    let today_live = state.upcoming_list.iter().any(|u| u.air_days == today);
    state.upcoming_cal.day = if state.upcoming_list.is_empty() {
        None
    } else if today_live {
        Some(today)
    } else {
        state.upcoming_list.iter().map(|u| u.air_days).min()
    };
    if let Some(day) = state.upcoming_cal.day {
        state.upcoming_cal.first = month_first(day);
    }
}

/// The 42 month-grid cells for the month starting at `first` (epoch days of
/// its 1st): full weeks starting Monday, filler days from the edge months
/// included so the grid never shifts shape. `counts` maps epoch days to
/// episode counts.
pub(in crate::app) fn cal_cells(
    first: i64,
    counts: &HashMap<i64, usize>,
    selected: Option<i64>,
    today: i64,
) -> Vec<CalCell> {
    let (year, month, _) = civil_from_days(first);
    let start = first - weekday_monday0(first) as i64;
    (0..42)
        .map(|k| {
            let epoch = start + k;
            let (y, m, d) = civil_from_days(epoch);
            CalCell {
                epoch: epoch as i32,
                day: d as i32,
                in_month: y == year && m == month,
                count: counts.get(&epoch).copied().unwrap_or(0) as i32,
                selected: selected == Some(epoch),
                today: epoch == today,
            }
        })
        .collect()
}

// Upcoming represents a series once, using its nearest announced episode.
// Catalog episode order is not guaranteed to match the release dates.
pub(in crate::app) fn next_upcoming_episode(
    series_id: &str,
    episodes: &[Video],
    watched: impl Fn(&Video) -> bool,
    today: i64,
) -> Option<(usize, i64)> {
    let (future, available, available_watched) =
        upcoming_tally(series_id, episodes, watched, today);
    if available == 0 || available_watched < available {
        return None;
    }
    future.into_iter().min_by_key(|(index, days)| {
        (
            *days,
            episodes[*index].season.unwrap_or(0),
            episodes[*index].episode.unwrap_or(0),
        )
    })
}
