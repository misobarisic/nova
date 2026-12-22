//! Fills Statistics (`JournalBridge`) from the loaded sessions. All figures
//! come from `stats`, all sentences from `backend_text`.
use super::review;
use super::stats::{self, Period, Range, Record, Summary, TitleSummary};
use super::*;
use crate::app::home::{civil_from_days, weekday_monday0};
use nova_ui_shared::{
    JournalBar, JournalBridge, JournalKinds, JournalRank, JournalSessionRow, YearReviewBridge,
};
use std::collections::VecDeque;

/// Titles, sessions and genres sent to the page.
const TITLES: usize = 50;
const SESSIONS: usize = 100;
const GENRES: usize = 5;
/// The full chart shows months up to this many, then years.
const MONTH_BARS: usize = 24;
const POSTER_WORKERS: usize = 3;

type TitleKey = (String, String);

/// What the page needs to know about a title beyond its sessions.
#[derive(Clone, Default, Debug, PartialEq)]
pub(super) struct TitleFacts {
    pub genres: Vec<String>,
    pub poster_url: String,
    /// A wide picture, for the title Year in review puts first.
    pub background_url: String,
}

/// A picture and how large it is decoded.
pub(super) type Picture = (String, ImageUse);

#[derive(Default)]
pub(super) struct PageState {
    /// Periods stepped back from the current one.
    back: i32,
    /// The period whose chart was last filled; a refresh keeps the chosen bar.
    shown: Option<(i32, i32)>,
    /// Saved title details, read once per title on a worker.
    saved: HashMap<TitleKey, TitleFacts>,
    /// Pictures asked for since the page opened, also those that failed.
    pictures: HashSet<String>,
}

/// Facts about titles: those a session recorded, then the library's, then the
/// saved details.
pub(super) struct Facts<'a> {
    recorded: HashMap<(&'a str, &'a str), TitleFacts>,
    library: HashMap<(&'a str, &'a str), &'a LibraryEntry>,
    saved: &'a HashMap<TitleKey, TitleFacts>,
}

impl<'a> Facts<'a> {
    pub fn new(
        records: &[Record<'a>],
        entries: &'a [LibraryEntry],
        saved: &'a HashMap<TitleKey, TitleFacts>,
    ) -> Self {
        let mut recorded: HashMap<(&str, &str), TitleFacts> = HashMap::new();
        for row in records.iter().map(|record| record.row) {
            if row.genres.is_empty() && row.poster_url.is_empty() {
                continue;
            }
            let facts = recorded
                .entry((&row.media_type, &row.title_id))
                .or_default();
            // Oldest first, so the latest known value stays.
            if !row.genres.is_empty() {
                facts.genres.clone_from(&row.genres);
            }
            if !row.poster_url.is_empty() {
                facts.poster_url.clone_from(&row.poster_url);
            }
        }
        Self {
            recorded,
            library: entries
                .iter()
                .map(|entry| ((entry.type_.as_str(), entry.id.as_str()), entry))
                .collect(),
            saved,
        }
    }

    pub fn of(&self, media_type: &str, title_id: &str) -> TitleFacts {
        let mut facts = self
            .recorded
            .get(&(media_type, title_id))
            .cloned()
            .unwrap_or_default();
        let mut fill = |genres: &[String], poster_url: &str| {
            let (genres, poster_url) = title_facts(genres, poster_url);
            if facts.genres.is_empty() {
                facts.genres = genres;
            }
            if facts.poster_url.is_empty() {
                facts.poster_url = poster_url;
            }
        };
        if let Some(entry) = self.library.get(&(media_type, title_id)) {
            fill(&entry.genres, &entry.poster_url);
            facts.background_url.clone_from(&entry.background_url);
        }
        if let Some(saved) = self
            .saved
            .get(&(media_type.to_owned(), title_id.to_owned()))
        {
            fill(&saved.genres, &saved.poster_url);
            if facts.background_url.is_empty() {
                facts.background_url.clone_from(&saved.background_url);
            }
        }
        facts
    }
}

pub(super) fn model<T: Clone + 'static>(rows: Vec<T>) -> slint::ModelRc<T> {
    Rc::new(VecModel::from(rows)).into()
}

pub(super) fn day_month(day: i64) -> (u32, u32) {
    let (_, month, date) = civil_from_days(day);
    (date, month)
}

pub(super) fn long_day(day: i64) -> String {
    let (date, month) = day_month(day);
    text::stats_long_day(weekday_monday0(day) as u32, date, month)
}

pub(super) fn cached_poster(url: &str) -> Image {
    cached_picture(url, ImageUse::DetailPoster)
}

pub(super) fn cached_picture(url: &str, size: ImageUse) -> Image {
    if url.is_empty() {
        return Image::default();
    }
    decoded_cache_get(&image_cache_key(url, size))
        .map(Image::from_rgba8)
        .unwrap_or_default()
}

pub(super) fn episode_line(row: &ViewingSession) -> String {
    if row.episode.is_empty() {
        row.title.clone()
    } else {
        format!("{} · {}", row.title, row.episode)
    }
}

/// Titles as ranked rows; bars run against `longest` seconds.
pub(super) fn title_rows(titles: &[TitleSummary], longest: f64, facts: &Facts) -> Vec<JournalRank> {
    titles
        .iter()
        .map(|title| {
            let poster = facts.of(&title.media_type, &title.title_id).poster_url;
            JournalRank {
                title: title.title.clone().into(),
                value: text::stats_duration(title.seconds).into(),
                detail: text::stats_title_detail(
                    title.is_movie(),
                    title.episodes,
                    title.finished.map(day_month),
                )
                .into(),
                fraction: (title.seconds / longest.max(1.0)) as f32,
                poster: cached_poster(&poster),
                poster_key: poster.into(),
            }
        })
        .collect()
}

pub(super) fn kinds(summary: &Summary) -> JournalKinds {
    let total = (summary.series_seconds + summary.movie_seconds).max(1.0);
    JournalKinds {
        series_share: (summary.series_seconds / total) as f32,
        series: text::stats_duration(summary.series_seconds).into(),
        movies: text::stats_duration(summary.movie_seconds).into(),
    }
}

/// The genres with the most time and the line that says how much is known.
pub(super) fn genre_rows(
    summary: &Summary,
    facts: &Facts,
    limit: usize,
) -> (Vec<JournalRank>, String) {
    let genres = stats::genres(&summary.titles, |title| {
        facts.of(&title.media_type, &title.title_id).genres
    });
    let longest = genres.seconds.first().map_or(1.0, |genre| genre.1);
    let rows = genres
        .seconds
        .iter()
        .take(limit)
        .map(|(genre, seconds)| JournalRank {
            title: genre.into(),
            value: text::stats_duration(*seconds).into(),
            fraction: (seconds / longest) as f32,
            ..Default::default()
        })
        .collect();
    (
        rows,
        text::stats_genres_note(genres.known, summary.titles.len()),
    )
}

/// A filled chart: its bars, the longest one and the two grid lines' texts.
pub(super) struct Chart {
    pub bars: Vec<JournalBar>,
    pub best: i32,
    pub top: String,
    pub half: String,
}

/// One bar before it is scaled; `seconds` is empty for days still to come.
struct TimeBar {
    label: String,
    tick: String,
    seconds: Option<f64>,
    detail: String,
}

fn best_of(values: impl Iterator<Item = f64>) -> i32 {
    let mut best = (0, f64::MIN);
    for (index, value) in values.enumerate() {
        if value > best.1 {
            best = (index, value);
        }
    }
    best.0 as i32
}

fn time_chart(bars: Vec<TimeBar>) -> Chart {
    let seconds = |bar: &TimeBar| bar.seconds.unwrap_or_default();
    let longest = bars.iter().map(seconds).fold(0.0, f64::max);
    let step = stats::axis_step(longest);
    Chart {
        best: best_of(bars.iter().map(seconds)),
        top: text::stats_duration(step * 2.0),
        half: text::stats_duration(step),
        bars: bars
            .into_iter()
            .map(|bar| JournalBar {
                fraction: (seconds(&bar) / (step * 2.0)) as f32,
                value: match bar.seconds {
                    None => String::new(),
                    Some(seconds) if seconds > 0.0 => text::stats_duration(seconds),
                    Some(_) => text::tr("Nothing").into(),
                }
                .into(),
                detail: if bar.seconds.is_none() {
                    text::tr("Not here yet").into()
                } else {
                    bar.detail.into()
                },
                label: bar.label.into(),
                tick: bar.tick.into(),
            })
            .collect(),
    }
}

/// Sessions by the hour they started.
pub(super) fn start_chart(summary: &Summary) -> Chart {
    let hours = &summary.start_hours;
    let largest = hours.iter().copied().max().unwrap_or_default();
    let step = stats::count_step(largest);
    let best = best_of(hours.iter().map(|count| *count as f64));
    Chart {
        best,
        top: (step * 2).to_string(),
        half: step.to_string(),
        bars: hours
            .iter()
            .enumerate()
            .map(|(hour, count)| JournalBar {
                label: text::stats_hour(hour).into(),
                tick: if hour % 6 == 0 {
                    format!("{hour:02}").into()
                } else {
                    Default::default()
                },
                fraction: (*count as f64 / (step * 2) as f64) as f32,
                value: text::stats_starts(*count).into(),
                detail: if hour as i32 == best {
                    text::tr("Your most usual hour").into()
                } else {
                    Default::default()
                },
            })
            .collect(),
    }
}

/// The titles of a longer stretch that took the most time.
fn leading_titles(summary: &Summary) -> String {
    summary
        .titles
        .iter()
        .take(3)
        .map(|title| title.title.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn period_chart(
    period: Period,
    range: &Range,
    today: i64,
    records: &[Record],
    summary: &Summary,
) -> Chart {
    let stretch = |label: String, tick: String, first: i64, last: i64| {
        let part = stats::summarize(records, first, last);
        TimeBar {
            label,
            tick,
            seconds: (first <= today).then_some(part.seconds),
            detail: leading_titles(&part),
        }
    };
    if matches!(period, Period::Week | Period::Month) {
        return time_chart(
            (range.first..=range.end)
                .enumerate()
                .map(|(index, day)| TimeBar {
                    label: long_day(day),
                    tick: if period == Period::Week {
                        text::stats_weekday(weekday_monday0(day) as u32).into()
                    } else if index % 7 == 0 {
                        (index + 1).to_string()
                    } else {
                        String::new()
                    },
                    seconds: (day <= today)
                        .then(|| summary.days.get(&day).copied().unwrap_or_default()),
                    detail: summary
                        .day_titles
                        .get(&day)
                        .map(|titles| titles.join(", "))
                        .unwrap_or_default(),
                })
                .collect(),
        );
    }
    let months = stats::months(range.first, range.end);
    if months.len() > MONTH_BARS {
        let years = months[0].0..=months[months.len() - 1].0;
        return time_chart(
            years
                .map(|year| {
                    stretch(
                        text::stats_year(year),
                        year.to_string(),
                        stats::day(year, 1, 1),
                        stats::day(year, 12, 31),
                    )
                })
                .collect(),
        );
    }
    let every = months.len() <= 12;
    time_chart(
        months
            .into_iter()
            .map(|(year, month)| {
                let (first, last) = stats::month_days(year, i64::from(month));
                stretch(
                    text::cal_month_title(month, year),
                    if every || month % 3 == 1 {
                        text::stats_month(month).into()
                    } else {
                        String::new()
                    },
                    first,
                    last,
                )
            })
            .collect(),
    )
}

fn period_label(period: Period, back: i32, range: &Range) -> String {
    let (year, month, date) = civil_from_days(range.first);
    match period {
        Period::Week => text::stats_week(back == 0, day_month(range.first), day_month(range.last)),
        Period::Month => text::cal_month_title(month, year),
        Period::Year => text::stats_year(year),
        Period::All => text::stats_since(date, month, year),
    }
}

/// Compared with as many days before, but only when the journal reaches back
/// over all of them.
fn comparison(
    period: Period,
    range: &Range,
    records: &[Record],
    first_record: i64,
    seconds: f64,
) -> Option<String> {
    let (first, last) = range.earlier.filter(|(first, _)| *first >= first_record)?;
    let earlier = stats::summarize(records, first, last).seconds;
    let (year, month, _) = civil_from_days(first);
    let than = match period {
        Period::Week => text::StatsEarlier::Week,
        Period::Month => text::StatsEarlier::Month(month, range.running),
        _ => text::StatsEarlier::Year(year, range.running),
    };
    Some(text::stats_comparison(seconds - earlier, than))
}

impl Bridge {
    pub(in crate::app) fn setup_viewing_journal(&self) {
        let Some(app) = self.app() else { return };
        let journal = app.global::<JournalBridge>();
        let bridge = self.clone();
        journal.on_opened(move || {
            {
                let mut state = bridge.shared.lock().unwrap();
                state.viewing_journal.page.pictures.clear();
            }
            if let Some(app) = bridge.app() {
                app.global::<YearReviewBridge>().set_open(false);
            }
            bridge.refresh_viewing_journal();
        });
        let bridge = self.clone();
        journal.on_select_period(move |period| {
            if let Some(app) = bridge.app() {
                app.global::<JournalBridge>().set_period(period.clamp(0, 3));
            }
            bridge.shared.lock().unwrap().viewing_journal.page.back = 0;
            bridge.refresh_viewing_journal();
        });
        let bridge = self.clone();
        journal.on_step_period(move |by| {
            {
                let mut state = bridge.shared.lock().unwrap();
                let page = &mut state.viewing_journal.page;
                page.back = page.back.saturating_sub(by.signum()).max(0);
            }
            bridge.refresh_viewing_journal();
        });
        self.setup_year_review();
    }

    /// Show what is loaded; `preload_viewing_journal` renders again once
    /// the scan is in.
    pub(super) fn render_viewing_journal(&self) {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        if profile_policy::entry_blocked() {
            return;
        }
        let Some(app) = self.app() else { return };
        let journal = app.global::<JournalBridge>();
        let today = calendar::calendar_today_days();
        let mut guard = self.shared.lock().unwrap();
        let state = &mut *guard;
        let JournalTracker {
            rows,
            error,
            page,
            review: reviewed_state,
            ..
        } = &mut state.viewing_journal;
        journal.set_error(if *error {
            text::tr(
                "Some viewing sessions could not be read. Your saved records have been preserved.",
            )
            .into()
        } else {
            SharedString::default()
        });
        let records = stats::records(rows.values().filter(|row| {
            policy
                .as_ref()
                .is_ok_and(|policy| policy.allows(&row.media_type, &row.title_id))
        }));
        let Some(first_record) = stats::first_day(&records) else {
            journal.set_blank(true);
            let review = app.global::<YearReviewBridge>();
            review.set_open(false);
            review.set_link_title(SharedString::default());
            return;
        };
        journal.set_blank(false);

        let period = Period::from_index(journal.get_period());
        let mut range = stats::range(period, page.back, today, first_record);
        // Removed sessions can leave the page before the first record.
        while page.back > 0 && range.last < first_record {
            page.back -= 1;
            range = stats::range(period, page.back, today, first_record);
        }
        let summary = stats::summarize(&records, range.first, range.last);
        let facts = Facts::new(&records, &state.entries, &page.saved);

        journal.set_period_label(period_label(period, page.back, &range).into());
        journal.set_can_go_back(stats::can_step_back(&range, period, first_record));
        journal.set_can_go_forward(period != Period::All && page.back > 0);
        journal.set_empty(summary.sessions.is_empty());
        let (hours, minutes) = text::stats_duration_parts(summary.seconds);
        journal.set_hero_hours(hours.into());
        journal.set_hero_minutes(minutes.into());
        journal.set_comparison(
            comparison(period, &range, &records, first_record, summary.seconds)
                .unwrap_or_else(|| text::stats_active_days(summary.days.len()))
                .into(),
        );
        journal.set_summary(
            text::stats_summary(
                summary.episodes_finished,
                summary.movies_finished,
                summary.days.len(),
                range.days().max(1) as usize,
                summary.titles.len(),
            )
            .into(),
        );

        let chart = period_chart(period, &range, today, &records, &summary);
        let starts = if period == Period::Week {
            Chart {
                bars: Vec::new(),
                best: 0,
                top: String::new(),
                half: String::new(),
            }
        } else {
            start_chart(&summary)
        };
        let shown = Some((journal.get_period(), page.back));
        if page.shown != shown || journal.get_bar() >= chart.bars.len() as i32 {
            page.shown = shown;
            journal.set_bar(chart.best);
            journal.set_start(starts.best);
        }
        journal.set_axis_top(chart.top.into());
        journal.set_axis_half(chart.half.into());
        journal.set_bars(model(chart.bars));
        journal.set_starts_top(starts.top.into());
        journal.set_starts_half(starts.half.into());
        journal.set_starts(model(starts.bars));

        let titles = &summary.titles[..summary.titles.len().min(TITLES)];
        let longest = titles.first().map_or(1.0, |title| title.seconds);
        let title_rows = title_rows(titles, longest, &facts);
        let posters = missing_posters(&title_rows, |row| (&row.poster, &row.poster_key));
        journal.set_titles(model(title_rows));
        journal.set_kinds(kinds(&summary));
        let (genres, genres_note) = genre_rows(&summary, &facts, GENRES);
        journal.set_genres(model(genres));
        journal.set_genres_note(genres_note.into());
        journal.set_sessions(model(
            summary
                .sessions
                .iter()
                .rev()
                .take(SESSIONS)
                .map(|visit| {
                    let start = visit.row.clock(visit.row.started_at);
                    let (date, month) = day_month((start / 86400) as i64);
                    JournalSessionRow {
                        title: episode_line(visit.row).into(),
                        detail: text::stats_session(
                            (date, month),
                            (start / 60 % 1440) as u32,
                            visit.row.completed_at.is_some(),
                            visit.row.rewatch,
                        )
                        .into(),
                        watched: text::stats_duration(visit.seconds).into(),
                    }
                })
                .collect(),
        ));
        journal.set_note(text::stats_note(summary.utc_days).into());

        let mut unknown = unknown_titles(&summary.titles, &facts, &page.saved);
        let mut pictures = posters;
        let review = app.global::<YearReviewBridge>();
        let reviewed = review.get_open();
        review::offer(&review, &records, range.last, today, reviewed_state);
        if reviewed {
            let needs = review::render(
                &review,
                &records,
                &facts,
                reviewed_state,
                &policy,
                (&state.entries, &state.progress),
            );
            pictures.extend(needs.pictures);
            for key in needs.titles {
                if !unknown.contains(&key) && !page.saved.contains_key(&key) {
                    unknown.push(key);
                }
            }
        }
        let pictures = page.new_pictures(pictures);
        drop(guard);
        if reviewed {
            self.show_review_day();
            self.draw_review_days();
        }
        self.load_journal_facts(unknown);
        self.load_journal_pictures(pictures);
    }

    /// Reads saved details of titles nothing else describes, then fills the
    /// page again. Each title is read once.
    pub(super) fn load_journal_facts(&self, titles: Vec<TitleKey>) {
        if titles.is_empty() {
            return;
        }
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let read: Vec<_> = titles
                .into_iter()
                .map(|(media_type, id)| {
                    let header = detail::read_meta_header_for(&media_type, &id).unwrap_or_default();
                    let facts = TitleFacts {
                        genres: header.genres,
                        poster_url: header.poster_url,
                        background_url: header.background_url,
                    };
                    ((media_type, id), facts)
                })
                .collect();
            let _ = profiles::invoke_from_event_loop(move || {
                let known = read
                    .iter()
                    .any(|(_, facts)| *facts != TitleFacts::default());
                let mut state = bridge.shared.lock().unwrap();
                state.viewing_journal.page.saved.extend(read);
                drop(state);
                if known
                    && bridge
                        .app()
                        .is_some_and(|app| app.global::<JournalBridge>().get_open())
                {
                    bridge.render_viewing_journal();
                }
            });
        });
    }

    /// Decodes pictures on a few workers while the page is open and puts each
    /// into the rows that name it.
    pub(super) fn load_journal_pictures(&self, urls: Vec<Picture>) {
        if urls.is_empty() {
            return;
        }
        let workers = urls.len().min(POSTER_WORKERS);
        let queue = Arc::new(Mutex::new(VecDeque::from(urls)));
        let live = Arc::new(AtomicBool::new(true));
        for _ in 0..workers {
            let (bridge, queue, live) = (self.clone(), queue.clone(), live.clone());
            profiles::thread::spawn(move || {
                while live.load(Ordering::Acquire) {
                    let Some((url, size)) = queue.lock().unwrap().pop_front() else {
                        return;
                    };
                    let pixels = display_pixels(&url, size);
                    let (bridge, live) = (bridge.clone(), live.clone());
                    let _ = profiles::invoke_from_event_loop(move || {
                        let Some(app) = bridge.app() else { return };
                        let journal = app.global::<JournalBridge>();
                        if !journal.get_open() {
                            // The rest is not needed; reopening asks again.
                            live.store(false, Ordering::Release);
                            return;
                        }
                        let Some(pixels) = pixels else {
                            if size == ImageUse::DetailBackdrop {
                                bridge.review_banner_failed(&url);
                            }
                            return;
                        };
                        let image = Image::from_rgba8(pixels);
                        if size == ImageUse::DetailBackdrop {
                            review::fill_banner(&app.global::<YearReviewBridge>(), &url, &image);
                            return;
                        }
                        fill_posters(&journal.get_titles(), &url, |row: &mut JournalRank| {
                            row.poster = image.clone();
                        });
                        review::fill_posters(&app.global::<YearReviewBridge>(), &url, &image);
                    });
                }
            });
        }
    }
}

/// A row that shows the picture `poster_key` names.
pub(super) trait PosterRow: Clone + 'static {
    fn poster_key(&self) -> &str;
}
impl PosterRow for JournalRank {
    fn poster_key(&self) -> &str {
        &self.poster_key
    }
}

pub(super) fn fill_posters<T: PosterRow>(
    rows: &slint::ModelRc<T>,
    url: &str,
    set: impl Fn(&mut T),
) {
    for index in 0..rows.row_count() {
        if let Some(mut row) = rows.row_data(index).filter(|row| row.poster_key() == url) {
            set(&mut row);
            rows.set_row_data(index, row);
        }
    }
}

pub(super) fn missing_posters<T>(
    rows: &[T],
    poster: impl Fn(&T) -> (&Image, &SharedString),
) -> Vec<Picture> {
    rows.iter()
        .map(poster)
        .filter(|(image, key)| !key.is_empty() && image.size().width == 0)
        .map(|(_, key)| (key.to_string(), ImageUse::DetailPoster))
        .collect()
}

/// Titles without genres or a picture whose saved details were not read yet.
pub(super) fn unknown_titles(
    titles: &[TitleSummary],
    facts: &Facts,
    saved: &HashMap<TitleKey, TitleFacts>,
) -> Vec<TitleKey> {
    titles
        .iter()
        .filter(|title| {
            let facts = facts.of(&title.media_type, &title.title_id);
            facts.genres.is_empty() || facts.poster_url.is_empty()
        })
        .map(TitleSummary::key)
        .filter(|key| !saved.contains_key(key))
        .collect()
}

impl PageState {
    /// Those of `pictures` not asked for since the page opened.
    fn new_pictures(&mut self, mut pictures: Vec<Picture>) -> Vec<Picture> {
        pictures.retain(|(url, size)| self.pictures.insert(image_cache_key(url, *size)));
        pictures
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::session;
    use super::*;

    #[test]
    fn the_week_chart_names_every_day_and_scales_to_a_round_line() {
        text::with_thread_language(nova_config::Language::English, || {
            let today = stats::day(2026, 12, 22);
            let at = today as u64 * 86400;
            let rows = [
                session("a", "Andor", at - 86400, 5400.0, false, false),
                session("b", "Dune", at - 86400 + 9000, 600.0, false, false),
            ];
            let records = stats::records(rows.iter());
            let range = stats::range(Period::Week, 0, today, today - 1);
            let summary = stats::summarize(&records, range.first, range.last);
            let chart = period_chart(Period::Week, &range, today, &records, &summary);
            assert_eq!(chart.bars.len(), 7);
            assert_eq!(
                (chart.best, chart.top.as_str(), chart.half.as_str()),
                (5, "2 h", "1 h")
            );
            let best = &chart.bars[5];
            assert_eq!(best.label, "Monday 21 December");
            assert_eq!(
                (best.tick.as_str(), best.value.as_str()),
                ("Mon", "1 h 40 min")
            );
            assert_eq!(best.detail, "Andor, Dune");
            assert_eq!(chart.bars[6].value, "Nothing");
            assert_eq!(
                period_label(Period::Week, 0, &range),
                "Last 7 days, 16 Dec – 22 Dec"
            );
            // The journal does not reach back over the week before.
            assert_eq!(
                comparison(Period::Week, &range, &records, today - 1, 1.0),
                None
            );
            assert!(
                comparison(Period::Week, &range, &records, today - 13, 6000.0)
                    .unwrap()
                    .contains("more than")
            );
        });
    }

    #[test]
    fn a_running_month_shows_the_days_to_come_and_a_long_journal_shows_years() {
        let today = stats::day(2026, 12, 22);
        let rows = [
            session(
                "a",
                "Andor",
                stats::day(2023, 5, 1) as u64 * 86400,
                60.0,
                false,
                false,
            ),
            session("b", "Dune", today as u64 * 86400, 60.0, false, false),
        ];
        let records = stats::records(rows.iter());
        let first = stats::first_day(&records).unwrap();
        let chart = |period| {
            let range = stats::range(period, 0, today, first);
            let summary = stats::summarize(&records, range.first, range.last);
            period_chart(period, &range, today, &records, &summary)
        };
        let month = chart(Period::Month);
        assert_eq!((month.bars.len(), month.best), (31, 21));
        assert!(month.bars[22].value.is_empty() && !month.bars[22].detail.is_empty());
        assert_eq!(chart(Period::Year).bars.len(), 12);
        let all = chart(Period::All);
        assert_eq!(all.bars.len(), 4);
        assert_eq!(all.bars[0].tick, "2023");
    }

    #[test]
    fn title_facts_prefer_what_the_sessions_recorded() {
        let mut first = session("a", "Show", 86400, 60.0, false, false);
        first.genres = vec!["Drama".into()];
        first.poster_url = "https://example.invalid/old.jpg".into();
        let mut second = session("b", "Show", 2 * 86400, 60.0, false, false);
        second.poster_url = "https://example.invalid/new.jpg".into();
        let other = session("c", "Film", 86400, 60.0, false, false);
        let rows = [first, second, other];
        let records = stats::records(rows.iter());
        let saved = HashMap::from([(
            ("series".to_owned(), "Film".to_owned()),
            TitleFacts {
                genres: vec!["Crime".into()],
                ..Default::default()
            },
        )]);
        let facts = Facts::new(&records, &[], &saved);
        assert_eq!(facts.of("series", "Show").genres, ["Drama"]);
        assert!(facts.of("series", "Show").poster_url.ends_with("new.jpg"));
        assert_eq!(facts.of("series", "Film").genres, ["Crime"]);
        assert_eq!(facts.of("movie", "Film"), TitleFacts::default());
        let summary = stats::summarize(&records, 0, 10);
        assert!(unknown_titles(&summary.titles, &facts, &saved).is_empty());
        assert_eq!(
            unknown_titles(&summary.titles, &facts, &HashMap::new()).len(),
            1
        );
    }

    #[test]
    fn the_page_follows_the_period_and_keeps_the_chosen_bar_on_refresh() {
        profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::the_page_follows_the_period_and_keeps_the_chosen_bar_on_refresh"
            ),
            |fixture| {
                let bridge = &fixture.bridge;
                bridge.setup_viewing_journal();
                let app = bridge.app().unwrap();
                let journal = app.global::<JournalBridge>();
                bridge.render_viewing_journal();
                assert!(journal.get_blank());
                let today = calendar::calendar_today_days();
                {
                    let mut state = bridge.shared.lock().unwrap();
                    let tracker = &mut state.viewing_journal;
                    tracker.loaded = true;
                    for (id, day, seconds) in [
                        ("a", today, 600.0),
                        ("b", today - 1, 1200.0),
                        ("c", today - 9, 60.0),
                    ] {
                        let row = session(id, id, day as u64 * 86400, seconds, true, false);
                        tracker.rows.insert(id.into(), row);
                    }
                }
                journal.invoke_opened();
                assert!(!journal.get_blank() && !journal.get_empty());
                assert_eq!(journal.get_hero_minutes(), "30");
                assert_eq!((journal.get_bars().row_count(), journal.get_bar()), (7, 5));
                assert_eq!(journal.get_titles().row_count(), 2);
                assert!(journal.get_can_go_back() && !journal.get_can_go_forward());
                journal.set_bar(2);
                bridge.refresh_viewing_journal();
                assert_eq!(journal.get_bar(), 2, "a refresh keeps the chosen day");
                journal.invoke_step_period(-1);
                assert_eq!(journal.get_hero_minutes(), "1");
                assert_eq!(journal.get_bar(), 4);
                assert!(!journal.get_can_go_back() && journal.get_can_go_forward());
                journal.invoke_select_period(3);
                assert_eq!(journal.get_hero_minutes(), "31");
                assert_eq!(journal.get_sessions().row_count(), 3);
                assert_eq!(journal.get_starts().row_count(), 24);
                assert!(!journal.get_can_go_back() && !journal.get_can_go_forward());
            },
        );
    }
}
