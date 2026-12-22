//! Statistics: choosing and stepping periods, the chart's keys, Year in review
//! and Back.
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use nova_ui_shared::{
    JournalBar, JournalBridge, JournalKinds, JournalRank, JournalSessionRow, ReviewFinish,
    YearReviewBridge,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, platform::Key};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn settle(app: &nova_ui::AppWindow) {
    for _ in 0..12 {
        for element in ElementQuery::from_root(app)
            .match_predicate(|_| true)
            .find_all()
        {
            let _ = (element.size(), element.absolute_position());
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(20));
    }
}

fn button(app: &nova_ui::AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::Button))
        .unwrap_or_else(|| panic!("missing journal button: {label}"))
}

fn labelled(app: &nova_ui::AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .next()
        .unwrap_or_else(|| panic!("missing journal control: {label}"))
}

fn click(element: &ElementHandle) {
    element.mock_single_click(slint::platform::PointerEventButton::Left);
}

fn press(app: &nova_ui::AppWindow, key: Key) {
    let text: SharedString = key.into();
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    settle(app);
}

fn model<T: Clone + 'static>(rows: impl IntoIterator<Item = T>) -> ModelRc<T> {
    Rc::new(VecModel::from_iter(rows)).into()
}

fn fill(journal: &JournalBridge) {
    journal.set_period(1);
    journal.set_period_label("December 2026".into());
    journal.set_can_go_back(true);
    journal.set_hero_hours("31".into());
    journal.set_hero_minutes("15".into());
    journal.set_comparison("2 h 10 min more than the same days in November".into());
    journal.set_summary("You finished 17 episodes and 2 movies.".into());
    let bars = |count: usize| {
        model((0..count).map(|i| JournalBar {
            label: format!("Day {}", i + 1).into(),
            tick: if i % 7 == 0 {
                format!("{}", i + 1).into()
            } else {
                "".into()
            },
            fraction: (i % 5) as f32 / 5.0,
            value: "1 h 5 min".into(),
            detail: "A longer title, Another one".into(),
        }))
    };
    journal.set_bars(bars(31));
    journal.set_bar(4);
    journal.set_axis_top("4 h".into());
    journal.set_axis_half("2 h".into());
    journal.set_starts(bars(24));
    journal.set_starts_top("10".into());
    journal.set_starts_half("5".into());
    let rank = |i: usize| JournalRank {
        title: format!("A longer title than the row can hold, number {i}").into(),
        value: "12 h 34 min".into(),
        detail: "12 episodes · finished 14 Dec".into(),
        fraction: 1.0 / (i + 1) as f32,
        ..Default::default()
    };
    journal.set_titles(model((0..8).map(rank)));
    journal.set_genres(model((0..5).map(|i| JournalRank {
        title: "Science fiction".into(),
        ..rank(i)
    })));
    journal.set_genres_note("Known for 7 of 8 titles.".into());
    journal.set_kinds(JournalKinds {
        series_share: 0.7,
        series: "22 h 5 min".into(),
        movies: "9 h 10 min".into(),
    });
    journal.set_sessions(model((0..6).map(|i| JournalSessionRow {
        title: format!("A longer title · S2 E{i} · The other side of midnight").into(),
        detail: "21 Dec, 21:52 · rewatch".into(),
        watched: "43 min".into(),
    })));
    journal.set_note("Time counts playback only.".into());
}

fn open_stats() -> nova_ui::AppWindow {
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova_ui::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_show_home(false);
    app.set_more_open(true);
    let journal = app.global::<JournalBridge>();
    fill(&journal);
    journal.set_open(true);
    app.window().show().unwrap();
    app
}

#[test]
fn periods_are_picked_and_stepped_with_full_touch_targets_at_every_width() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::periods_are_picked_and_stepped_with_full_touch_targets_at_every_width"
    )) {
        return;
    }
    let app = open_stats();
    let journal = app.global::<JournalBridge>();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let (picked, stepped) = (calls.clone(), calls.clone());
    journal.on_select_period(move |period| picked.borrow_mut().push(("period", period)));
    journal.on_step_period(move |by| stepped.borrow_mut().push(("step", by)));
    for width in [320, 412, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 3200));
        settle(&app);
        for label in ["Week", "Month", "Year", "All"] {
            let tab = labelled(&app, label);
            let x = tab.absolute_position().x;
            assert!(
                x >= 0.0 && x + tab.size().width <= width as f32 + 0.5,
                "{label} is on screen at {width}px"
            );
            assert!(tab.size().height >= 44.0, "{label} is a full touch target");
        }
        for text in ["ViewingJournalPage", "RankRow", "StatsLine", "SplitBar"] {
            for part in ElementHandle::find_by_element_type_name(&app, text) {
                for row in part.query_descendants().match_type_name("Text").find_all() {
                    let x = row.absolute_position().x;
                    assert!(
                        x >= -0.5 && x + row.size().width <= width as f32 + 0.5,
                        "{:?} in {text} fits {width}px: {x} + {}",
                        row.accessible_label(),
                        row.size().width
                    );
                }
            }
        }
        // Nothing lies in the future of the running month.
        let later = button(&app, "Later");
        assert_eq!(later.accessible_enabled(), Some(false));
        assert!(later.size().width >= 44.0 && later.size().height >= 44.0);
        click(&later);
        click(&button(&app, "Earlier"));
        click(&labelled(&app, "Year"));
        settle(&app);
        assert_eq!(calls.take(), [("step", -1), ("period", 2)]);
    }
    assert_eq!(
        ElementHandle::find_by_element_type_name(&app, "RankRow").count(),
        5 + 5,
        "five titles before Show more, and the genres"
    );
    click(&button(&app, "Show 3 more"));
    settle(&app);
    assert_eq!(
        ElementHandle::find_by_element_type_name(&app, "RankRow").count(),
        8 + 5
    );
}

#[test]
fn a_remote_reaches_the_stepping_the_chart_and_the_longer_lists() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::a_remote_reaches_the_stepping_the_chart_and_the_longer_lists"
    )) {
        return;
    }
    let app = open_stats();
    app.window().set_size(slint::PhysicalSize::new(412, 915));
    settle(&app);
    let journal = app.global::<JournalBridge>();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let (picked, stepped) = (calls.clone(), calls.clone());
    journal.on_select_period(move |period| picked.borrow_mut().push(("period", period)));
    journal.on_step_period(move |by| stepped.borrow_mut().push(("step", by)));
    // The period row holds the first focus.
    press(&app, Key::RightArrow);
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    // Later is not there yet in the running month, so nothing happens.
    press(&app, Key::RightArrow);
    press(&app, Key::Return);
    assert_eq!(calls.take(), [("period", 2), ("step", -1)]);
    press(&app, Key::DownArrow);
    press(&app, Key::RightArrow);
    assert_eq!(journal.get_bar(), 5);
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    let more = button(&app, "Show fewer");
    let y = more.absolute_position().y;
    assert!(
        y > 0.0 && y + more.size().height < 915.0,
        "the focused control is scrolled into view: {y}"
    );
    press(&app, Key::DownArrow);
    press(&app, Key::LeftArrow);
    assert_eq!(journal.get_start(), 0);
    press(&app, Key::RightArrow);
    assert_eq!(journal.get_start(), 1);
}

#[test]
fn an_empty_period_and_an_empty_journal_say_so_and_leave_the_figures_out() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::an_empty_period_and_an_empty_journal_say_so_and_leave_the_figures_out"
    )) {
        return;
    }
    let app = open_stats();
    app.window().set_size(slint::PhysicalSize::new(412, 915));
    let journal = app.global::<JournalBridge>();
    journal.set_empty(true);
    settle(&app);
    let shown = |text: &str| ElementHandle::find_by_accessible_label(&app, text).count() > 0;
    assert!(shown(
        "Nothing watched in this period. Go back to an earlier one, or start something."
    ));
    assert!(shown("Week"));
    journal.set_blank(true);
    settle(&app);
    assert!(shown("Your story starts here"));
    assert!(!shown("Week"));
    assert_eq!(journal.get_bars().row_count(), 31);
}

#[test]
fn back_closes_journal_and_returns_to_more_without_navigating_home() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::back_closes_journal_and_returns_to_more_without_navigating_home"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova_ui::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_show_home(false);
    app.set_more_open(true);
    app.global::<JournalBridge>().set_open(true);
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.window().show().unwrap();
    settle(&app);
    let text: slint::SharedString = slint::platform::Key::Escape.into();
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    settle(&app);
    assert!(!app.global::<JournalBridge>().get_open());
    assert!(app.get_more_open());
    assert!(!app.get_show_home());
}

#[test]
fn the_year_opens_from_stats_and_back_returns_there() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::the_year_opens_from_stats_and_back_returns_there"
    )) {
        return;
    }
    let app = open_stats();
    let journal = app.global::<JournalBridge>();
    let review = app.global::<YearReviewBridge>();
    review.set_link_title("2026 in review".into());
    review.set_years(model(["2026", "2025"].map(SharedString::from)));
    review.set_days_open(model((0..12 * 31).map(|cell| cell < 60)));
    review.set_day(33);
    review.set_months_short(model((1..=12).map(|m| SharedString::from(m.to_string()))));
    review.set_finished(model((0..12).map(|i| ReviewFinish {
        title: format!("Finished {i}").into(),
        ..Default::default()
    })));
    let weak = app.as_weak();
    review.on_opened(move || {
        weak.unwrap().global::<YearReviewBridge>().set_open(true);
    });
    let weak = app.as_weak();
    review.on_select_year(move |index| {
        weak.unwrap()
            .global::<YearReviewBridge>()
            .set_selected(index);
    });
    let weak = app.as_weak();
    review.on_select_day(move |cell| weak.unwrap().global::<YearReviewBridge>().set_day(cell));
    let shown = |text: &str| ElementHandle::find_by_accessible_label(&app, text).count() > 0;
    for (width, height) in [(412, 915), (1440, 900)] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        settle(&app);
        assert!(!shown("Year in review"));
        click(&button(&app, "2026 in review"));
        settle(&app);
        assert!(review.get_open() && shown("Year in review"));
        click(&labelled(&app, "2025"));
        settle(&app);
        assert_eq!(review.get_selected(), 1);
        click(&labelled(&app, "2026"));
        settle(&app);
        press(&app, Key::Escape);
        assert!(!review.get_open() && journal.get_open(), "back to Stats");
        assert!(shown("Month"));
    }
    // The same with keys: period, stepping, chart, then the year.
    app.window().set_size(slint::PhysicalSize::new(412, 915));
    settle(&app);
    // After a mouse the first press only shows where the focus is.
    for _ in 0..4 {
        press(&app, Key::DownArrow);
    }
    press(&app, Key::Return);
    assert!(review.get_open());
    press(&app, Key::RightArrow);
    assert_eq!(review.get_selected(), 1);
    press(&app, Key::DownArrow);
    press(&app, Key::RightArrow);
    assert_eq!(review.get_day(), 34);
    press(&app, Key::UpArrow);
    assert_eq!(review.get_day(), 3, "up goes to the month before");
    for _ in 0..40 {
        if shown("Show 4 more") {
            press(&app, Key::Return);
        }
        if shown("Show fewer") {
            break;
        }
        press(&app, Key::DownArrow);
    }
    assert!(shown("Finished 11"), "every finished title");
    press(&app, Key::Back);
    assert!(!review.get_open() && journal.get_open());
    press(&app, Key::Back);
    assert!(!journal.get_open() && app.get_more_open());
}
