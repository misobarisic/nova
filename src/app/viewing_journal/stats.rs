//! Day ranges and sums over viewing sessions. Nothing here knows the UI or
//! storage, so every figure of Statistics and Year in review can be tested.
use super::ViewingSession;
use crate::app::home::{civil_from_days, days_from_civil};
use std::collections::BTreeMap;

/// Sessions less than this apart count as one sitting.
const SITTING_GAP: u64 = 30 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Period {
    Week,
    Month,
    Year,
    All,
}

impl Period {
    pub fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Week,
            1 => Self::Month,
            2 => Self::Year,
            _ => Self::All,
        }
    }
}

/// One shown period. Days are counted from the Unix epoch, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range {
    pub first: i64,
    /// Never later than today.
    pub last: i64,
    /// The last day the chart shows; later than `last` in a running month.
    pub end: i64,
    /// Today cuts the period short.
    pub running: bool,
    /// The same number of days before, for the comparison.
    pub earlier: Option<(i64, i64)>,
}

impl Range {
    pub fn days(&self) -> i64 {
        self.last - self.first + 1
    }
}

pub(super) fn day(year: i64, month: u32, day: u32) -> i64 {
    days_from_civil(year, month, day)
}

/// First and last day of a month, where `month` may run past either end of
/// the year (0 is the December before).
pub(super) fn month_days(year: i64, month: i64) -> (i64, i64) {
    let start = |month: i64| {
        let index = month - 1;
        day(
            year + index.div_euclid(12),
            index.rem_euclid(12) as u32 + 1,
            1,
        )
    };
    (start(month), start(month + 1) - 1)
}

/// The period `back` steps before the current one. `first_record` is the day
/// the journal starts.
pub(super) fn range(period: Period, back: i32, today: i64, first_record: i64) -> Range {
    let back = i64::from(back.max(0));
    let (year, month, _) = civil_from_days(today);
    let cut = |first: i64, end: i64, earlier: (i64, i64)| {
        let last = end.min(today);
        let running = last < end;
        // A running period is measured against as many days of the one before.
        let earlier_last = if running {
            earlier.1.min(earlier.0 + (last - first))
        } else {
            earlier.1
        };
        Range {
            first,
            last,
            end,
            running,
            earlier: Some((earlier.0, earlier_last)),
        }
    };
    match period {
        // Always seven whole days, so a week is never almost empty on Monday.
        Period::Week => {
            let last = today - 7 * back;
            Range {
                first: last - 6,
                last,
                end: last,
                running: false,
                earlier: Some((last - 13, last - 7)),
            }
        }
        Period::Month => {
            let month = i64::from(month) - back;
            let (first, end) = month_days(year, month);
            cut(first, end, month_days(year, month - 1))
        }
        Period::Year => {
            let year = year - back;
            let whole = |year: i64| (day(year, 1, 1), day(year, 12, 31));
            let mut range = cut(whole(year).0, whole(year).1, whole(year - 1));
            if range.running {
                // The same date a year ago, also after a leap day.
                let (_, month, date) = civil_from_days(range.last);
                let date = date.min(if month == 2 { 28 } else { 31 });
                range.earlier = Some((whole(year - 1).0, day(year - 1, month, date)));
            }
            range
        }
        Period::All => {
            let first = first_record.min(today);
            Range {
                first,
                last: today,
                end: today,
                running: false,
                earlier: None,
            }
        }
    }
}

/// How many steps back still hold a record.
pub(super) fn can_step_back(range: &Range, period: Period, first_record: i64) -> bool {
    period != Period::All && range.first > first_record
}

/// A session with its days worked out once.
pub(super) struct Record<'a> {
    pub row: &'a ViewingSession,
    days: Vec<(i64, f64)>,
}

impl Record<'_> {
    /// The days something of the session was watched on.
    pub fn days(&self) -> impl Iterator<Item = i64> + '_ {
        self.days.iter().map(|(day, _)| *day)
    }
}

pub(super) fn records<'a>(rows: impl Iterator<Item = &'a ViewingSession>) -> Vec<Record<'a>> {
    let mut records: Vec<_> = rows
        .map(|row| Record {
            row,
            days: row.day_seconds(),
        })
        .filter(|record| !record.days.is_empty())
        .collect();
    records.sort_by(|a, b| (a.row.started_at, &a.row.id).cmp(&(b.row.started_at, &b.row.id)));
    records
}

pub(super) fn first_day(records: &[Record]) -> Option<i64> {
    records.iter().flat_map(Record::days).min()
}

/// The part of a session that lies in the period.
#[derive(Clone, Copy)]
pub(super) struct Visit<'a> {
    pub row: &'a ViewingSession,
    pub seconds: f64,
}

impl ViewingSession {
    pub(super) fn day_of(&self, at: u64) -> i64 {
        (self.clock(at) / 86400) as i64
    }
    pub(super) fn is_movie(&self) -> bool {
        self.media_type == "movie"
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TitleSummary {
    pub media_type: String,
    pub title_id: String,
    pub title: String,
    pub seconds: f64,
    /// Different episodes watched, finished or not.
    pub episodes: usize,
    /// The last day in the period the whole title was finished.
    pub finished: Option<i64>,
}

impl TitleSummary {
    pub fn is_movie(&self) -> bool {
        self.media_type == "movie"
    }
    pub fn key(&self) -> (String, String) {
        (self.media_type.clone(), self.title_id.clone())
    }
}

/// A title seen to the end.
pub(super) struct Finish<'a> {
    pub row: &'a ViewingSession,
    pub day: i64,
}

#[derive(Default)]
pub(super) struct Summary<'a> {
    pub seconds: f64,
    /// Watched seconds of every day with something watched.
    pub days: BTreeMap<i64, f64>,
    /// Titles watched on each of them, in the order they were started.
    pub day_titles: BTreeMap<i64, Vec<&'a str>>,
    /// Oldest first.
    pub sessions: Vec<Visit<'a>>,
    /// Most watched first.
    pub titles: Vec<TitleSummary>,
    pub episodes_finished: usize,
    pub movies_finished: usize,
    /// One entry per title, by date.
    pub finished: Vec<Finish<'a>>,
    pub rewatches: Vec<Finish<'a>>,
    pub series_seconds: f64,
    pub movie_seconds: f64,
    /// Sessions by the hour they started.
    pub start_hours: [usize; 24],
    /// Some of the days are UTC days.
    pub utc_days: bool,
}

/// Everything watched from `first_day` to `last_day`, both included.
pub(super) fn summarize<'a>(rows: &[Record<'a>], first_day: i64, last_day: i64) -> Summary<'a> {
    let within = |day: &i64| (first_day..=last_day).contains(day);
    let mut summary = Summary::default();
    let mut titles: BTreeMap<(&str, &str), TitleSummary> = BTreeMap::new();
    let mut episodes: BTreeMap<(&str, &str), std::collections::BTreeSet<&str>> = BTreeMap::new();
    for record in rows {
        let row = record.row;
        let mut seconds = 0.0;
        for (day, amount) in record.days.iter().filter(|(day, _)| within(day)) {
            seconds += amount;
            *summary.days.entry(*day).or_default() += amount;
            let names = summary.day_titles.entry(*day).or_default();
            if !names.contains(&row.title.as_str()) {
                names.push(&row.title);
            }
        }
        if seconds <= 0.0 {
            continue;
        }
        summary.seconds += seconds;
        summary.sessions.push(Visit { row, seconds });
        summary.utc_days |= !row.has_local_days();
        if row.is_movie() {
            summary.movie_seconds += seconds;
        } else {
            summary.series_seconds += seconds;
        }
        if within(&row.day_of(row.started_at)) {
            summary.start_hours[(row.clock(row.started_at) / 3600 % 24) as usize] += 1;
        }
        let key = (row.media_type.as_str(), row.title_id.as_str());
        let title = titles.entry(key).or_insert_with(|| TitleSummary {
            media_type: row.media_type.clone(),
            title_id: row.title_id.clone(),
            ..Default::default()
        });
        // The name as it was last known.
        if !row.title.is_empty() {
            title.title.clone_from(&row.title);
        }
        title.seconds += seconds;
        episodes.entry(key).or_default().insert(&row.episode_id);
        if let Some(day) = row.completed_at.map(|at| row.day_of(at)).filter(within) {
            if row.is_movie() {
                summary.movies_finished += 1;
            } else {
                summary.episodes_finished += 1;
            }
            if row.rewatch {
                summary.rewatches.push(Finish { row, day });
            }
        }
        if let Some(day) = row
            .title_completed_at
            .map(|at| row.day_of(at))
            .filter(within)
        {
            title.finished = title.finished.max(Some(day));
            if !summary
                .finished
                .iter()
                .any(|old| old.row.media_type == row.media_type && old.row.title_id == row.title_id)
            {
                summary.finished.push(Finish { row, day });
            }
        }
    }
    for (key, title) in &mut titles {
        title.episodes = episodes.get(key).map_or(0, |seen| seen.len());
    }
    summary.titles = titles.into_values().collect();
    summary.titles.sort_by(|a, b| {
        b.seconds
            .total_cmp(&a.seconds)
            .then_with(|| a.title.cmp(&b.title))
    });
    summary.finished.sort_by_key(|finish| finish.day);
    summary
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Genres {
    /// Seconds of the titles that have the genre, most first. A title counts
    /// in each of its genres.
    pub seconds: Vec<(String, f64)>,
    /// Titles whose genres are known.
    pub known: usize,
}

pub(super) fn genres(
    titles: &[TitleSummary],
    genres_of: impl Fn(&TitleSummary) -> Vec<String>,
) -> Genres {
    let mut result = Genres::default();
    let mut seconds = BTreeMap::<String, f64>::new();
    for title in titles {
        let genres = genres_of(title);
        result.known += usize::from(!genres.is_empty());
        for genre in genres {
            *seconds.entry(genre).or_default() += title.seconds;
        }
    }
    result.seconds = seconds.into_iter().collect();
    result
        .seconds
        .sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    result
}

/// The longest run of days with something watched: its first day and length.
/// The latest one wins between equals.
pub(super) fn longest_run(days: &BTreeMap<i64, f64>) -> Option<(i64, i64)> {
    let mut best: Option<(i64, i64)> = None;
    let mut run: Option<(i64, i64)> = None;
    for day in days.keys() {
        let next = match run {
            Some((first, length)) if first + length == *day => (first, length + 1),
            _ => (*day, 1),
        };
        run = Some(next);
        if best.is_none_or(|(_, length)| next.1 >= length) {
            best = Some(next);
        }
    }
    best
}

pub(super) fn longest_day(days: &BTreeMap<i64, f64>) -> Option<(i64, f64)> {
    days.iter()
        .map(|(day, seconds)| (*day, *seconds))
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
}

pub(super) struct Sitting<'a> {
    pub seconds: f64,
    pub sessions: Vec<&'a ViewingSession>,
}

/// The most time in one go: sessions with only short breaks between them.
pub(super) fn longest_sitting<'a>(sessions: &[Visit<'a>]) -> Option<Sitting<'a>> {
    let mut best: Option<Sitting> = None;
    let mut current: Option<(Sitting, u64)> = None;
    for visit in sessions {
        let row = visit.row;
        let end = row.updated_at.max(row.started_at);
        let (sitting, _) = match current.take() {
            Some((mut sitting, last)) if row.started_at < last.saturating_add(SITTING_GAP) => {
                sitting.seconds += visit.seconds;
                sitting.sessions.push(row);
                current.insert((sitting, last.max(end)))
            }
            _ => current.insert((
                Sitting {
                    seconds: visit.seconds,
                    sessions: vec![row],
                },
                end,
            )),
        };
        if best
            .as_ref()
            .is_none_or(|best| sitting.seconds > best.seconds)
        {
            best = Some(Sitting {
                seconds: sitting.seconds,
                sessions: sitting.sessions.clone(),
            });
        }
    }
    best
}

/// The amount at half the chart's height: a round step whose double covers
/// the longest bar. `None` for bars that need no axis.
pub(super) fn axis_step(longest: f64) -> f64 {
    const MINUTES: [f64; 15] = [
        15.0, 30.0, 60.0, 120.0, 180.0, 300.0, 600.0, 900.0, 1200.0, 1800.0, 3000.0, 6000.0,
        12000.0, 30000.0, 60000.0,
    ];
    MINUTES
        .iter()
        .map(|minutes| minutes * 60.0)
        .find(|step| step * 2.0 >= longest)
        .unwrap_or(longest / 2.0)
}

pub(super) fn count_step(largest: usize) -> usize {
    [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000]
        .into_iter()
        .find(|step| step * 2 >= largest)
        .unwrap_or(largest.div_ceil(2))
}

/// 0 for nothing, then four levels at 1, 2 and 4 hours.
pub(super) fn heat(seconds: f64) -> usize {
    match seconds {
        s if s.is_nan() || s <= 0.0 => 0,
        s if s < 3600.0 => 1,
        s if s < 7200.0 => 2,
        s if s < 14400.0 => 3,
        _ => 4,
    }
}

/// The months from `first` to `last`, as (year, month).
pub(super) fn months(first: i64, last: i64) -> Vec<(i64, u32)> {
    let (mut year, mut month, _) = civil_from_days(first);
    let (last_year, last_month, _) = civil_from_days(last);
    let mut months = Vec::new();
    while (year, month) <= (last_year, last_month) {
        months.push((year, month));
        (year, month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
    }
    months
}

#[cfg(test)]
mod tests {
    use super::super::tests::session;
    use super::*;

    fn at(day: i64, hour: u64) -> u64 {
        day as u64 * 86400 + hour * 3600
    }

    fn sum<'a>(rows: &'a [ViewingSession], first: i64, last: i64) -> Summary<'a> {
        summarize(&records(rows.iter()), first, last)
    }

    #[test]
    fn periods_step_back_and_compare_with_as_many_days_before() {
        let today = day(2026, 3, 30);
        let week = range(Period::Week, 1, today, 0);
        assert_eq!((week.first, week.last), (today - 13, today - 7));
        assert_eq!(week.earlier, Some((today - 20, today - 14)));
        // 30 days of March against the 28 February has.
        let month = range(Period::Month, 0, today, 0);
        assert_eq!((month.first, month.last), (day(2026, 3, 1), today));
        assert_eq!(month.end, day(2026, 3, 31));
        assert!(month.running);
        assert_eq!(month.earlier, Some((day(2026, 2, 1), day(2026, 2, 28))));
        let early = range(Period::Month, 0, day(2026, 3, 5), 0);
        assert_eq!(early.earlier, Some((day(2026, 2, 1), day(2026, 2, 5))));
        // Stepping over New Year; a whole month compares with a whole month.
        let december = range(Period::Month, 3, today, 0);
        assert_eq!(
            (december.first, december.last),
            (day(2025, 12, 1), day(2025, 12, 31))
        );
        assert!(!december.running);
        assert_eq!(
            december.earlier,
            Some((day(2025, 11, 1), day(2025, 11, 30)))
        );
        let year = range(Period::Year, 0, today, 0);
        assert_eq!(year.days(), 89);
        assert_eq!(year.earlier, Some((day(2025, 1, 1), day(2025, 3, 30))));
        let leap = range(Period::Year, 0, day(2028, 2, 29), 0);
        assert_eq!(leap.earlier, Some((day(2027, 1, 1), day(2027, 2, 28))));
        let past = range(Period::Year, 1, today, 0);
        assert_eq!((past.last, past.running), (day(2025, 12, 31), false));
        let all = range(Period::All, 4, today, today - 9);
        assert_eq!((all.first, all.days(), all.earlier), (today - 9, 10, None));
        assert!(can_step_back(&month, Period::Month, month.first - 1));
        assert!(!can_step_back(&month, Period::Month, month.first));
        assert!(!can_step_back(&all, Period::All, 0));
    }

    #[test]
    fn a_summary_covers_exactly_its_days() {
        let start = day(2025, 12, 31);
        let mut night = session("night", "Film", at(start, 23), 120.0, true, false);
        night.media_type = "movie".into();
        night.completed_at = Some(at(start + 1, 1));
        night.title_completed_at = night.completed_at;
        night.days = BTreeMap::from([(start as u64, 30.0), (start as u64 + 1, 90.0)]);
        let mut second = session("second", "Show", at(start + 1, 20), 1500.0, true, true);
        second.episode_id = "e2".into();
        second.title_completed_at = None;
        let rows = [
            night,
            second,
            session("third", "Show", at(start + 3, 20), 1200.0, false, false),
        ];
        let year = sum(&rows, day(2026, 1, 1), day(2026, 12, 31));
        assert_eq!(year.seconds, 2790.0);
        assert_eq!(year.days.len(), 2);
        assert_eq!((year.movie_seconds, year.series_seconds), (90.0, 2700.0));
        // The film began in the old year and ended in the new one.
        assert_eq!((year.movies_finished, year.episodes_finished), (1, 1));
        assert_eq!(year.start_hours.iter().sum::<usize>(), 2);
        assert_eq!(year.start_hours[20], 2);
        assert_eq!(year.titles[0].title, "Show");
        assert_eq!(year.titles[0].episodes, 2);
        assert_eq!(year.titles[0].finished, None);
        assert_eq!(year.titles[1].finished, Some(start + 1));
        assert_eq!(year.finished.len(), 1);
        assert_eq!(year.rewatches.len(), 1);
        assert_eq!(year.day_titles[&(start + 1)], ["Film", "Show"]);
        assert!(year.utc_days);
        let old = sum(&rows, day(2025, 1, 1), start);
        assert_eq!((old.seconds, old.movies_finished), (30.0, 0));
        assert_eq!(sum(&rows, start + 10, start + 20).sessions.len(), 0);
    }

    #[test]
    fn invalid_day_values_neither_count_as_days_nor_as_time() {
        let mut row = session("odd", "Show", at(20000, 5), 60.0, false, false);
        row.days.insert(20001, f64::NAN);
        row.days.insert(20002, 0.0);
        row.days.insert(20003, f64::INFINITY);
        let rows = [row];
        let all = sum(&rows, 0, 30000);
        assert_eq!((all.days.len(), all.seconds), (1, 60.0));
        assert_eq!(first_day(&records(rows.iter())), Some(20000));
        let mut empty = session("none", "Show", at(1, 0), 0.0, false, false);
        empty.days.clear();
        assert!(records([empty].iter()).is_empty());
    }

    #[test]
    fn the_same_id_of_two_types_stays_two_titles_and_a_title_finishes_once() {
        let mut rows = [
            session("a", "id", at(5, 1), 30.0, true, false),
            session("b", "id", at(6, 1), 40.0, true, false),
            session("c", "id", at(9, 1), 40.0, true, true),
        ];
        rows[1].media_type = "movie".into();
        rows[2].media_type = "movie".into();
        let all = sum(&rows, 0, 10);
        assert_eq!(all.titles.len(), 2);
        assert_eq!(all.titles[0].finished, Some(9));
        assert_eq!(
            all.finished.iter().map(|f| f.day).collect::<Vec<_>>(),
            [5, 6]
        );
    }

    #[test]
    fn genres_count_every_title_and_say_how_many_are_known() {
        let title = |id: &str, seconds| TitleSummary {
            title_id: id.into(),
            seconds,
            ..Default::default()
        };
        let titles = [title("a", 100.0), title("b", 50.0), title("c", 10.0)];
        let result = genres(&titles, |title| match title.title_id.as_str() {
            "a" => vec!["Drama".into()],
            "b" => vec!["Crime".into(), "Drama".into()],
            _ => vec![],
        });
        assert_eq!(result.known, 2);
        assert_eq!(
            result.seconds,
            [("Drama".to_string(), 150.0), ("Crime".into(), 50.0)]
        );
    }

    #[test]
    fn runs_days_and_sittings_find_the_longest() {
        let days = BTreeMap::from([(1, 1.0), (2, 9.0), (5, 1.0), (6, 9.0), (7, 1.0)]);
        assert_eq!(longest_run(&days), Some((5, 3)));
        assert_eq!(longest_day(&days), Some((2, 9.0)));
        assert_eq!(longest_run(&BTreeMap::new()), None);
        let mut rows = [
            session("a", "Show", 10_000, 1000.0, false, false),
            session("b", "Show", 11_200, 1000.0, false, false),
            session("c", "Film", 20_000, 1500.0, false, false),
        ];
        rows[0].updated_at = 11_000;
        rows[1].updated_at = 12_200;
        let all = sum(&rows, 0, 1);
        let sitting = longest_sitting(&all.sessions).unwrap();
        assert_eq!((sitting.seconds, sitting.sessions.len()), (2000.0, 2));
        // Half an hour between them ends the sitting.
        rows[1].started_at = 11_000 + SITTING_GAP;
        let all = sum(&rows, 0, 1);
        assert_eq!(longest_sitting(&all.sessions).unwrap().seconds, 1500.0);
        assert!(longest_sitting(&[]).is_none());
    }

    #[test]
    fn axis_steps_months_and_heat_levels() {
        assert_eq!(axis_step(0.0), 900.0);
        assert_eq!(axis_step(3600.0), 1800.0);
        assert_eq!(axis_step(3601.0), 3600.0);
        assert!(axis_step(1e9) * 2.0 >= 1e9);
        assert_eq!((count_step(0), count_step(3), count_step(41)), (1, 2, 50));
        assert_eq!(
            [0.0, f64::NAN, 1.0, 3600.0, 7200.0, 14400.0].map(heat),
            [0, 0, 1, 2, 3, 4]
        );
        assert_eq!(
            months(day(2025, 11, 30), day(2026, 1, 1)),
            [(2025, 11), (2025, 12), (2026, 1)]
        );
        assert_eq!(month_days(2026, 0), month_days(2025, 12));
        assert_eq!(month_days(2026, 13), (day(2027, 1, 1), day(2027, 1, 31)));
    }
}
