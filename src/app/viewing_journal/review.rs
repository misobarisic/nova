//! Fills Year in review (`YearReviewBridge`): one calendar year of the
//! sessions Statistics shows, with the same sums.
use super::page;
use super::page::{
    Facts, Picture, PosterRow, day_month, episode_line, genre_rows, long_day, model, start_chart,
    title_rows,
};
use super::stats::{self, Finish, Record, Summary};
use super::*;
use crate::app::home::civil_from_days;
use nova_ui_shared::{JournalRank, ReviewFinish, ReviewMoment, ReviewMonth, YearReviewBridge};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// The grid of days: a row for each month, a column for each date.
const COLUMNS: usize = 31;
const CELLS: usize = 12 * COLUMNS;
/// Titles under the most watched one.
const RUNNERS_UP: usize = 4;
const GENRES: usize = 6;
/// A year whose first record is later than this is said to be incomplete.
const LATE_START: i64 = 7;

/// What the page shows between two refreshes.
#[derive(Default)]
pub(super) struct ReviewState {
    /// The year on show; a refresh keeps the day chosen in it.
    shown: Option<i64>,
    /// The year Statistics offers.
    offered: Option<i64>,
    /// How large the page draws a cell and the gap, before scaling.
    size: Option<(f32, f32)>,
    year: i64,
    /// Watched seconds of each cell; `None` where no day can be chosen.
    days: Vec<Option<f64>>,
    details: BTreeMap<usize, String>,
    /// Wide pictures that could not be loaded.
    no_banner: HashSet<String>,
}

/// Every year with records, the latest first.
pub(super) fn years(records: &[Record]) -> Vec<i64> {
    let mut years: Vec<_> = records
        .iter()
        .flat_map(Record::days)
        .map(|day| civil_from_days(day).0)
        .collect();
    years.sort_unstable_by(|a, b| b.cmp(a));
    years.dedup();
    years
}

/// The year Statistics offers beside a period: its own, or the nearest one
/// before it that has records.
pub(super) fn offered(years: &[i64], year: i64) -> Option<usize> {
    years
        .iter()
        .position(|with_records| *with_records <= year)
        .or(years.len().checked_sub(1))
}

fn cell_day(year: i64, cell: usize) -> Option<i64> {
    let month = (cell / COLUMNS) as u32 + 1;
    let date = (cell % COLUMNS) as u32 + 1;
    let day = stats::day(year, month, date);
    // The 30th of February would be a day in March.
    (civil_from_days(day) == (year, month, date)).then_some(day)
}

fn day_cell(day: i64) -> usize {
    let (_, month, date) = civil_from_days(day);
    (month as usize - 1) * COLUMNS + date as usize - 1
}

/// The colours of the grid as straight RGBA.
struct GridColors {
    levels: Vec<[u8; 4]>,
    /// A day before the first record or still to come.
    outside: [u8; 4],
}

/// Draws the year with cells of `cell` pixels, `gap` apart: rounded squares by
/// the time watched, nothing where the month has no such day.
fn draw_grid(
    year: i64,
    days: &[Option<f64>],
    cell: f32,
    gap: f32,
    colors: &GridColors,
) -> SharedPixelBuffer<Rgba8Pixel> {
    let pitch = cell + gap;
    let edge = |index: usize, end: f32| (index as f32 * pitch + end).round().max(0.0) as usize;
    let width = edge(COLUMNS - 1, cell).max(1);
    let height = edge(11, cell).max(1);
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width as u32, height as u32);
    let pixels = buffer.make_mut_slice();
    let radius = (cell / 6.0).clamp(1.0, 12.0);
    for (index, seconds) in days.iter().enumerate() {
        if cell_day(year, index).is_none() {
            continue;
        }
        let color = match seconds {
            Some(seconds) => colors
                .levels
                .get(stats::heat(*seconds))
                .copied()
                .unwrap_or(colors.outside),
            None => colors.outside,
        };
        let (column, row) = (index % COLUMNS, index / COLUMNS);
        let (left, right) = (edge(column, 0.0), edge(column, cell).min(width));
        let (top, bottom) = (edge(row, 0.0), edge(row, cell).min(height));
        // Distance into the corner's circle, one pixel of soft edge.
        let inset = |at: usize, from: usize, to: usize| {
            let middle = at as f32 + 0.5;
            (radius - (middle - from as f32))
                .max(radius - (to as f32 - middle))
                .max(0.0)
        };
        for y in top..bottom {
            let dy = inset(y, top, bottom);
            for x in left..right {
                let dx = inset(x, left, right);
                let cover = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                let [r, g, b, a] = color;
                pixels[y * width + x] =
                    Rgba8Pixel::new(r, g, b, (f32::from(a) * cover).round() as u8);
            }
        }
    }
    buffer
}

fn rgba(color: slint::Color) -> [u8; 4] {
    [color.red(), color.green(), color.blue(), color.alpha()]
}

fn joined(names: impl Iterator<Item = String>) -> String {
    let mut seen = Vec::new();
    for name in names {
        if !seen.contains(&name) {
            seen.push(name);
        }
    }
    text::stats_list(&seen, 3)
}

/// The year's few special facts, each only when there is something to it.
/// `scenes` are the titles with bookmarks set in the year, most first.
fn moments(summary: &Summary, scenes: &[(String, usize)]) -> Vec<ReviewMoment> {
    let mut rows = Vec::new();
    let mut add = |label: &str, value: String, detail: String| {
        rows.push(ReviewMoment {
            label: text::tr(label).into(),
            value: value.into(),
            detail: detail.into(),
        });
    };
    if let Some((day, seconds)) = stats::longest_day(&summary.days) {
        let titles = joined(summary.day_titles[&day].iter().map(|t| t.to_string()));
        add(
            "Longest day",
            long_day(day),
            format!("{}: {titles}", text::stats_duration(seconds)),
        );
    }
    if let Some((first, length)) =
        stats::longest_run(&summary.days).filter(|(_, length)| *length > 1)
    {
        add(
            "Longest run of days",
            text::stats_days_in_a_row(length as usize),
            text::stats_from_to(day_month(first), day_month(first + length - 1)),
        );
    }
    if let Some(sitting) = stats::longest_sitting(&summary.sessions) {
        let first = sitting.sessions[0];
        add(
            "Longest sitting",
            text::stats_duration(sitting.seconds),
            format!(
                "{}: {}",
                text::stats_sitting(
                    sitting.sessions.len(),
                    day_month(first.day_of(first.started_at)),
                ),
                joined(sitting.sessions.iter().map(|row| row.title.clone()))
            ),
        );
    }
    if let Some(first) = summary.sessions.first() {
        add(
            "First of the year",
            episode_line(first.row),
            long_day(first.row.day_of(first.row.started_at)),
        );
    }
    if !summary.rewatches.is_empty() {
        let movies = summary
            .rewatches
            .iter()
            .filter(|finish| finish.row.is_movie())
            .count();
        add(
            "Watched again",
            joined(summary.rewatches.iter().map(|f| f.row.title.clone())),
            text::stats_counted_finishes(summary.rewatches.len() - movies, movies),
        );
    }
    if let Some((title, most)) = scenes.first() {
        let total = scenes.iter().map(|(_, count)| count).sum();
        let leads = scenes.get(1).is_none_or(|(_, count)| count < most);
        add(
            "Scenes you saved",
            text::stats_bookmarks(total),
            text::stats_bookmark_titles(scenes.len(), leads.then_some(title)),
        );
    }
    rows
}

fn month_rows(
    year: i64,
    first_record: i64,
    today: i64,
    records: &[Record],
    facts: &Facts,
) -> Vec<ReviewMonth> {
    let months: Vec<_> = (1..=12)
        .map(|month| (month, stats::month_days(year, i64::from(month))))
        .filter(|(_, (first, last))| *first <= today && *last >= first_record)
        .map(|(month, (first, last))| (month, stats::summarize(records, first, last)))
        .collect();
    let longest = months
        .iter()
        .map(|(_, summary)| summary.seconds)
        .fold(1.0, f64::max);
    months
        .iter()
        .map(|(month, summary)| {
            let Some(title) = summary.titles.first() else {
                return ReviewMonth {
                    label: text::stats_month(*month).into(),
                    title: text::tr("Nothing").into(),
                    ..Default::default()
                };
            };
            let poster = facts.of(&title.media_type, &title.title_id).poster_url;
            ReviewMonth {
                label: text::stats_month(*month).into(),
                title: title.title.clone().into(),
                value: text::stats_duration(summary.seconds).into(),
                fraction: (summary.seconds / longest) as f32,
                poster: page::cached_poster(&poster),
                poster_key: poster.into(),
            }
        })
        .collect()
}

fn finish_row(finish: &Finish, facts: &Facts) -> ReviewFinish {
    let row = finish.row;
    let poster = facts.of(&row.media_type, &row.title_id).poster_url;
    ReviewFinish {
        title: row.title.clone().into(),
        detail: text::stats_finish_date(day_month(finish.day), row.rewatch).into(),
        poster: page::cached_poster(&poster),
        poster_key: poster.into(),
    }
}

impl PosterRow for ReviewMonth {
    fn poster_key(&self) -> &str {
        &self.poster_key
    }
}
impl PosterRow for ReviewFinish {
    fn poster_key(&self) -> &str {
        &self.poster_key
    }
}

impl Bridge {
    pub(super) fn setup_year_review(&self) {
        let Some(app) = self.app() else { return };
        let review = app.global::<YearReviewBridge>();
        let bridge = self.clone();
        review.on_opened(move || {
            let Some(app) = bridge.app() else { return };
            bridge.shared.lock().unwrap().viewing_journal.review.shown = None;
            // Filled before it is built, so nothing moves while it comes in.
            app.global::<YearReviewBridge>().set_open(true);
            bridge.render_viewing_journal();
        });
        let bridge = self.clone();
        review.on_select_year(move |index| {
            let Some(app) = bridge.app() else { return };
            app.global::<YearReviewBridge>().set_selected(index);
            bridge.render_viewing_journal();
        });
        let bridge = self.clone();
        review.on_select_day(move |cell| {
            let Some(app) = bridge.app() else { return };
            app.global::<YearReviewBridge>().set_day(cell);
            bridge.show_review_day();
        });
        let bridge = self.clone();
        review.on_resized(move |cell, gap| {
            bridge.shared.lock().unwrap().viewing_journal.review.size = Some((cell, gap));
            bridge.draw_review_days();
        });
    }

    pub(super) fn show_review_day(&self) {
        let Some(app) = self.app() else { return };
        let review = app.global::<YearReviewBridge>();
        let state = self.shared.lock().unwrap();
        let page = &state.viewing_journal.review;
        let cell = usize::try_from(review.get_day()).unwrap_or_default();
        let Some((day, seconds)) =
            cell_day(page.year, cell).zip(page.days.get(cell).copied().flatten())
        else {
            return;
        };
        review.set_day_title(long_day(day).into());
        review.set_day_detail(page.details.get(&cell).cloned().unwrap_or_default().into());
        review.set_day_value(if seconds > 0.0 {
            text::stats_duration(seconds).into()
        } else {
            text::tr("Nothing").into()
        });
    }

    pub(super) fn draw_review_days(&self) {
        let Some(app) = self.app() else { return };
        let review = app.global::<YearReviewBridge>();
        let scale = app.window().scale_factor().max(0.1);
        let colors = GridColors {
            levels: review.get_heat().iter().map(rgba).collect(),
            outside: rgba(review.get_no_day()),
        };
        let state = self.shared.lock().unwrap();
        let page = &state.viewing_journal.review;
        let Some((cell, gap)) = page.size.filter(|(cell, _)| *cell > 0.0) else {
            return;
        };
        if page.days.len() == CELLS {
            review.set_grid(Image::from_rgba8(draw_grid(
                page.year,
                &page.days,
                cell * scale,
                gap * scale,
                &colors,
            )));
        }
    }

    /// Without the wide picture the page shows the poster instead.
    pub(super) fn review_banner_failed(&self, url: &str) {
        let Some(app) = self.app() else { return };
        let review = app.global::<YearReviewBridge>();
        if review.get_banner_key() == url {
            review.set_banner_key(SharedString::default());
        }
        self.shared
            .lock()
            .unwrap()
            .viewing_journal
            .review
            .no_banner
            .insert(url.to_owned());
    }
}

/// The row in Statistics that opens the page: the shown period's own year, or
/// the nearest one with records.
pub(super) fn offer(
    review: &YearReviewBridge,
    records: &[Record],
    last_day: i64,
    today: i64,
    state: &mut ReviewState,
) {
    let years = years(records);
    let Some(year) = offered(&years, civil_from_days(last_day).0).map(|index| years[index]) else {
        review.set_link_title(SharedString::default());
        return;
    };
    state.offered = Some(year);
    review.set_link_title(text::review_link(year).into());
    review.set_link_detail(
        text::tr(if year == civil_from_days(today).0 {
            "Your year on one page, so far"
        } else {
            "Your year on one page"
        })
        .into(),
    );
}

/// What a filled page still lacks.
#[derive(Default)]
pub(super) struct Needs {
    pub pictures: Vec<Picture>,
    /// Titles whose saved details may know more.
    pub titles: Vec<(String, String)>,
}

/// Fills the open page.
pub(super) fn render(
    review: &YearReviewBridge,
    records: &[Record],
    facts: &Facts,
    state: &mut ReviewState,
    policy: &Result<profile_policy::TitlePolicySnapshot, String>,
    library: (&[LibraryEntry], &HashMap<String, EpisodeProgress>),
) -> Needs {
    let today = calendar::calendar_today_days();
    let years = years(records);
    let first_record = stats::first_day(records).unwrap_or(today);
    review.set_years(model(
        years.iter().map(|year| year.to_string().into()).collect(),
    ));
    let selected = match state.shown {
        // Opened from Statistics, or the year on show lost its last session.
        None => state.offered.and_then(|year| offered(&years, year)),
        Some(_) => usize::try_from(review.get_selected())
            .ok()
            .filter(|index| *index < years.len()),
    }
    .unwrap_or_default();
    review.set_selected(selected as i32);
    let Some(year) = years.get(selected).copied() else {
        return Needs::default();
    };
    let year_first = stats::day(year, 1, 1);
    let first = year_first.max(first_record);
    let end = stats::day(year, 12, 31);
    let last = end.min(today).max(first);
    let summary = stats::summarize(records, first, last);
    let (hours, minutes) = text::stats_duration_parts(summary.seconds);
    review.set_hero_hours(hours.into());
    review.set_hero_minutes(minutes.into());
    review.set_intro(
        text::review_intro(
            year,
            last < end,
            text::stats_summary(
                summary.episodes_finished,
                summary.movies_finished,
                summary.days.len(),
                (last - first + 1) as usize,
                summary.titles.len(),
            ),
            (first - year_first > LATE_START).then(|| long_day(first)),
        )
        .into(),
    );
    fill_days(review, state, &summary, year, first..=last);

    let mut needs = Needs {
        titles: page::unknown_titles(&summary.titles, facts, &HashMap::new()),
        ..Default::default()
    };
    fill_favourites(review, &summary, facts, state, &mut needs);
    let months = month_rows(year, first_record, today, records, facts);
    needs.pictures.extend(page::missing_posters(&months, |row| {
        (&row.poster, &row.poster_key)
    }));
    review.set_months(model(months));
    let finished: Vec<_> = summary
        .finished
        .iter()
        .map(|finish| finish_row(finish, facts))
        .collect();
    needs
        .pictures
        .extend(page::missing_posters(&finished, |row| {
            (&row.poster, &row.poster_key)
        }));
    review.set_finished_note(text::review_finished(finished.len()).into());
    review.set_finished(model(finished));
    let scenes = bookmarks::saved_scenes(library.0, library.1, policy, first..=last);
    review.set_moments(model(moments(&summary, &scenes)));

    review.set_kinds(page::kinds(&summary));
    let (genres, genres_note) = genre_rows(&summary, facts, GENRES);
    review.set_genres(model(genres));
    review.set_genres_note(genres_note.into());
    let starts = start_chart(&summary);
    if state.shown != Some(year) {
        review.set_start(starts.best);
    }
    review.set_starts_top(starts.top.into());
    review.set_starts_half(starts.half.into());
    review.set_starts(model(starts.bars));
    review.set_note(
        format!(
            "{} {}",
            text::stats_note(summary.utc_days),
            text::tr("Everything here comes from this profile’s own sessions.")
        )
        .into(),
    );
    state.shown = Some(year);
    needs
}

fn fill_days(
    review: &YearReviewBridge,
    state: &mut ReviewState,
    summary: &Summary,
    year: i64,
    shown: std::ops::RangeInclusive<i64>,
) {
    state.year = year;
    state.days = (0..CELLS)
        .map(|cell| {
            cell_day(year, cell)
                .filter(|day| shown.contains(day))
                .map(|day| summary.days.get(&day).copied().unwrap_or_default())
        })
        .collect();
    state.details = summary
        .day_titles
        .iter()
        .map(|(day, titles)| (day_cell(*day), titles.join(", ")))
        .collect();
    if state.shown != Some(year) {
        let best = stats::longest_day(&summary.days).map_or(*shown.start(), |(day, _)| day);
        review.set_day(day_cell(best) as i32);
    }
    review.set_grid_label(text::review_grid_label(year).into());
    review.set_months_short(model(
        (1..=12)
            .map(|month| text::stats_month(month).into())
            .collect(),
    ));
    review.set_days_open(model(
        state.days.iter().map(Option::is_some).collect::<Vec<_>>(),
    ));
}

/// The most watched title large, then the ones after it.
fn fill_favourites(
    review: &YearReviewBridge,
    summary: &Summary,
    facts: &Facts,
    state: &ReviewState,
    needs: &mut Needs,
) {
    let shown = &summary.titles[..summary.titles.len().min(RUNNERS_UP + 1)];
    let longest = shown.first().map_or(1.0, |title| title.seconds);
    let mut titles = title_rows(shown, longest, facts);
    needs.pictures = page::missing_posters(&titles, |row| (&row.poster, &row.poster_key));
    if let Some(best) = shown.first() {
        review.set_favourite(titles.remove(0));
        let banner = facts.of(&best.media_type, &best.title_id).background_url;
        if banner.is_empty() {
            needs.titles.push(best.key());
        }
        let banner = if state.no_banner.contains(&banner) {
            String::new()
        } else {
            banner
        };
        let picture = page::cached_picture(&banner, ImageUse::DetailBackdrop);
        if !banner.is_empty() && picture.size().width == 0 {
            needs
                .pictures
                .insert(0, (banner.clone(), ImageUse::DetailBackdrop));
        }
        // A picture that was cleaned from memory meanwhile stays on the page.
        if review.get_banner_key() != banner || picture.size().width > 0 {
            review.set_banner(picture);
        }
        review.set_banner_key(banner.into());
    }
    review.set_titles(model(titles));
}

pub(super) fn fill_banner(review: &YearReviewBridge, url: &str, image: &Image) {
    if review.get_banner_key() == url {
        review.set_banner(image.clone());
    }
}

pub(super) fn fill_posters(review: &YearReviewBridge, url: &str, image: &Image) {
    page::fill_posters(&review.get_titles(), url, |row: &mut JournalRank| {
        row.poster = image.clone();
    });
    page::fill_posters(&review.get_months(), url, |row: &mut ReviewMonth| {
        row.poster = image.clone();
    });
    page::fill_posters(&review.get_finished(), url, |row: &mut ReviewFinish| {
        row.poster = image.clone();
    });
    let mut favourite = review.get_favourite();
    if favourite.poster_key == url {
        favourite.poster = image.clone();
        review.set_favourite(favourite);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::session;
    use super::*;

    #[test]
    fn the_grid_has_a_place_for_every_date_and_none_for_the_others() {
        assert_eq!((0..CELLS).filter_map(|c| cell_day(2026, c)).count(), 365);
        assert_eq!((0..CELLS).filter_map(|c| cell_day(2028, c)).count(), 366);
        for cell in 0..CELLS {
            if let Some(day) = cell_day(2026, cell) {
                assert_eq!(day_cell(day), cell);
            }
        }
        assert_eq!(cell_day(2026, COLUMNS + 28), None, "29 February 2026");
    }

    #[test]
    fn the_drawn_grid_colours_days_by_time_and_leaves_gaps_clear() {
        let mut days = vec![Some(0.0); CELLS];
        days[1] = Some(5.0 * 3600.0);
        days[2] = None;
        let colors = GridColors {
            levels: (0..5).map(|level| [level * 10, 0, 0, 255]).collect(),
            outside: [200, 0, 0, 128],
        };
        let image = draw_grid(2026, &days, 10.0, 2.0, &colors);
        assert_eq!((image.width(), image.height()), (31 * 12 - 2, 12 * 12 - 2));
        let at = |x: usize, y: usize| image.as_slice()[y * image.width() as usize + x];
        assert_eq!((at(5, 5).r, at(5, 5).a), (0, 255));
        assert_eq!(at(17, 5).r, 40);
        assert_eq!((at(29, 5).r, at(29, 5).a), (200, 128));
        assert_eq!(at(11, 5).a, 0, "between two days");
        assert_eq!(at(28 * 12 + 5, 17).a, 0, "29 February 2026");
        // Fractional sizes of scaled screens stay inside the picture.
        let odd = draw_grid(2026, &days, 8.37, 3.1, &colors);
        assert_eq!(odd.width(), (30.0f32 * 11.47 + 8.37).round() as u32);
    }

    #[test]
    fn years_are_those_with_records_and_statistics_offers_the_nearest() {
        let at = |year| stats::day(year, 5, 1) as u64 * 86400;
        let rows = [
            session("a", "Show", at(2023), 60.0, false, false),
            session("b", "Show", at(2026), 60.0, false, false),
            session("c", "Show", at(2026) + 86400, 60.0, false, false),
        ];
        let years = years(&stats::records(rows.iter()));
        assert_eq!(years, [2026, 2023]);
        assert_eq!(offered(&years, 2026), Some(0));
        assert_eq!(offered(&years, 2024), Some(1));
        assert_eq!(offered(&years, 2020), Some(1));
        assert_eq!(offered(&[], 2026), None);
    }

    #[test]
    fn moments_name_only_what_happened() {
        text::with_thread_language(nova_config::Language::English, || {
            let at = stats::day(2026, 11, 3) as u64 * 86400 + 72000;
            let one = [session("a", "Dune", at, 600.0, false, false)];
            let records = stats::records(one.iter());
            let summary = stats::summarize(&records, 0, 30000);
            let labels = |rows: &[ReviewMoment]| {
                rows.iter().map(|r| r.label.to_string()).collect::<Vec<_>>()
            };
            assert_eq!(
                labels(&moments(&summary, &[])),
                ["Longest day", "Longest sitting", "First of the year"]
            );
            let rows = [
                session("a", "Dune", at, 600.0, true, true),
                session("b", "Andor", at + 86400, 900.0, true, false),
            ];
            let records = stats::records(rows.iter());
            let summary = stats::summarize(&records, 0, 30000);
            let all = moments(&summary, &[("Dune".into(), 3), ("Andor".into(), 1)]);
            assert_eq!(all.len(), 6);
            assert_eq!(all[0].value, "Wednesday 4 November");
            assert_eq!(all[0].detail, "15 min: Andor");
            assert_eq!(all[1].value, "2 days in a row");
            assert_eq!(all[1].detail, "3 Nov to 4 Nov");
            assert_eq!(all[2].detail, "On 4 Nov: Andor");
            assert_eq!(all[4].value, "Dune");
            assert_eq!(all[5].value, "4 bookmarks");
            assert_eq!(all[5].detail, "In 2 titles, most in Dune");
        });
    }

    #[test]
    fn the_page_opens_on_the_offered_year_and_keeps_the_chosen_day() {
        profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::the_page_opens_on_the_offered_year_and_keeps_the_chosen_day"
            ),
            |fixture| {
                let bridge = &fixture.bridge;
                bridge.setup_viewing_journal();
                let app = bridge.app().unwrap();
                let journal = app.global::<nova_ui_shared::JournalBridge>();
                let review = app.global::<YearReviewBridge>();
                bridge.render_viewing_journal();
                assert_eq!(review.get_link_title(), "", "nothing recorded yet");
                let this_year = civil_from_days(calendar::calendar_today_days()).0;
                {
                    let mut state = bridge.shared.lock().unwrap();
                    let tracker = &mut state.viewing_journal;
                    tracker.loaded = true;
                    for (id, year, month) in [
                        ("a", this_year - 2, 5),
                        ("b", this_year - 2, 6),
                        ("c", this_year, 1),
                    ] {
                        let at = stats::day(year, month, 1) as u64 * 86400;
                        let mut row = session(id, id, at, 3600.0, true, false);
                        row.title_completed_at = Some(at + 3600);
                        tracker.rows.insert(id.into(), row);
                    }
                }
                journal.invoke_opened();
                journal.invoke_select_period(2);
                assert_eq!(
                    review.get_link_title(),
                    format!("{this_year} in review").as_str()
                );
                review.invoke_opened();
                assert!(review.get_open());
                assert_eq!(review.get_years().row_count(), 2);
                assert_eq!((review.get_selected(), review.get_day()), (0, 0));
                review.invoke_select_year(1);
                assert_eq!(review.get_finished().row_count(), 2);
                // The first record is from May, so January cannot be chosen.
                assert_eq!(review.get_days_open().row_data(0), Some(false));
                assert_eq!(review.get_months().row_count(), 8);
                let june = 5 * COLUMNS as i32;
                review.invoke_select_day(june);
                assert_eq!(review.get_day_value(), "1 h");
                assert_eq!(review.get_day_detail(), "b");
                bridge.refresh_viewing_journal();
                assert_eq!((review.get_selected(), review.get_day()), (1, june));
                review.invoke_resized(10.0, 2.0);
                assert!(review.get_grid().size().width > 0);
                // Statistics opened again starts without the review.
                journal.invoke_opened();
                assert!(!review.get_open());
            },
        );
    }
}
