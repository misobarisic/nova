//! Narrow season picker: one clipped row, independent horizontal/vertical
//! gestures, selected-card reveal, and the desktop grid after a resize.

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition, VecModel};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn idle(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
}

fn element(app: &nova::AppWindow, id: &str) -> ElementHandle {
    ElementHandle::find_by_element_id(app, &format!("DetailEpisodesModule::{id}"))
        .next()
        .unwrap_or_else(|| panic!("missing {id}"))
}

fn season(app: &nova::AppWindow, number: usize) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, &format!("Season {number}"))
        .find(|element| {
            element.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button)
        })
        .expect("season card")
}

fn center(element: &ElementHandle) -> LogicalPosition {
    let p = element.absolute_position();
    let size = element.size();
    LogicalPosition::new(p.x + size.width / 2.0, p.y + size.height / 2.0)
}

fn drag(app: &nova::AppWindow, start: LogicalPosition, dx: f32, dy: f32) {
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: start,
            button: slint::platform::PointerEventButton::Left,
        });
    idle(150);
    for step in 1..=6 {
        app.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: LogicalPosition::new(
                    start.x + dx * step as f32 / 6.0,
                    start.y + dy * step as f32 / 6.0,
                ),
            });
        idle(25);
    }
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: LogicalPosition::new(start.x + dx, start.y + dy),
            button: slint::platform::PointerEventButton::Left,
        });
    idle(500);
}

fn setup() -> (nova::AppWindow, Rc<RefCell<Vec<i32>>>) {
    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(360, 1000));
    app.set_animations(false);
    app.set_touch_menus(true);
    app.set_modal_visible(true);
    app.set_modal_episodes(true);
    app.set_detail_tab(3);
    app.set_selected_title("Season rail".into());
    app.set_season_names(
        Rc::new(VecModel::from(
            (1..=8)
                .map(|n| format!("Season {n}").into())
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    app.set_season_cards(
        Rc::new(VecModel::from(
            (1..=8)
                .map(|n| nova::SeasonCard {
                    name: format!("Season {n}").into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    app.set_season_combo_idx(0);
    app.set_episode_rows(
        Rc::new(VecModel::from(
            (1..=15)
                .map(|n| nova::EpisodeRow {
                    text: format!("Episode {n}").into(),
                    lines: 2,
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    let picks = Rc::new(RefCell::new(Vec::new()));
    let picked = picks.clone();
    app.on_season_picked(move |index| picked.borrow_mut().push(index));
    app.window().show().unwrap();
    // The page rises into place when it opens; each frame has to be read for
    // the animation to advance.
    for _ in 0..60 {
        idle(16);
        let _ = element(&app, "episode_toolbar").absolute_position();
    }
    (app, picks)
}

#[test]
fn narrow_seasons_stay_in_one_row_and_swipes_do_not_select_or_trap_the_page() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "narrow_seasons_stay_in_one_row_and_swipes_do_not_select_or_trap_the_page"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    quick_touch_swipes_keep_their_axis();
    let (app, picks) = setup();
    let rail = element(&app, "season_flick");
    let grid = element(&app, "season_grid");
    let first = season(&app, 1);
    let first_y = first.absolute_position().y;
    assert!(
        (season(&app, 2).absolute_position().y - first_y).abs() < 1.0,
        "narrow seasons must share one row"
    );
    assert!((rail.size().height - first.size().height).abs() < 1.0);
    assert!(rail.absolute_position().x + rail.size().width <= 360.0);
    assert!(grid.size().width > rail.size().width);
    assert!(
        (grid.size().height - first.size().height).abs() < 1.0,
        "all season cards must fit in the single row"
    );

    let before = grid.absolute_position();
    drag(
        &app,
        LogicalPosition::new(
            rail.absolute_position().x + 200.0,
            first_y + first.size().height / 2.0,
        ),
        -150.0,
        12.0,
    );
    let after = grid.absolute_position();
    assert!(
        after.x < before.x - 60.0,
        "horizontal drag must move seasons"
    );
    assert!(
        (after.y - before.y).abs() < 1.0,
        "horizontal drag must not move the page"
    );
    assert!(
        picks.borrow().is_empty(),
        "a swipe must not select a season"
    );

    // Keyboard/restored selection must expose the selected season fully.
    app.set_season_combo_idx(7);
    settle(&app);
    let last = season(&app, 8);
    assert!(last.absolute_position().x >= rail.absolute_position().x - 1.0);
    assert!(
        last.absolute_position().x + last.size().width
            <= rail.absolute_position().x + rail.size().width + 1.0
    );

    let before_y = grid.absolute_position().y;
    drag(&app, center(&last), 2.0, -100.0);
    assert!(
        grid.absolute_position().y < before_y - 30.0,
        "vertical drag over seasons must scroll the page"
    );
    assert!(picks.borrow().is_empty());

    // A stationary tap still selects the card after the preceding swipes.
    let tap = center(&last);
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: tap,
            button: slint::platform::PointerEventButton::Left,
        });
    idle(150);
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: tap,
            button: slint::platform::PointerEventButton::Left,
        });
    idle(100);
    assert_eq!(*picks.borrow(), vec![7]);

    app.window().set_size(slint::PhysicalSize::new(1200, 1000));
    idle(200);
    assert!(
        element(&app, "season_grid").size().height > season(&app, 1).size().height + 12.0,
        "desktop seasons must use multiple rows"
    );
    assert!(
        element(&app, "season_grid").size().width
            <= element(&app, "season_flick").size().width + 1.0
    );
}

fn touch(app: &nova::AppWindow, position: LogicalPosition, phase: i_slint_core::input::TouchPhase) {
    app.window()
        .dispatch_event(slint::platform::WindowEvent::internal(
            slint::platform::InternalEvent::Touch {
                id: 1,
                position: i_slint_core::lengths::LogicalPoint::new(position.x, position.y),
                phase,
                event_time: None,
                history: Default::default(),
            },
        ));
}

fn quick_touch_swipes_keep_their_axis() {
    use i_slint_core::input::TouchPhase;
    for scenario in ["diagonal", "pause", "vertical"] {
        let (app, picks) = setup();
        let rail = element(&app, "season_flick");
        let grid = element(&app, "season_grid");
        let before = grid.absolute_position();
        let start = LogicalPosition::new(rail.absolute_position().x + 180.0, center(&rail).y);
        touch(&app, start, TouchPhase::Started);
        // Move immediately, including across the gap between cards, before
        // Slint's delayed press arrives. No stationary 150ms pre-drag hold.
        idle(16);
        let mut end = start;
        for step in 1..=8 {
            let (dx, dy) = match scenario {
                "vertical" => (step as f32 * 0.5, step as f32 * -15.0),
                _ => (step as f32 * -18.0, step as f32 * 3.0),
            };
            end = LogicalPosition::new(start.x + dx, start.y + dy);
            touch(&app, end, TouchPhase::Moved);
            idle(16);
            if scenario == "pause" && step == 7 {
                // Pausing a captured drag must not hand it to the page.
                idle(350);
            }
        }
        touch(&app, end, TouchPhase::Ended);
        idle(16);
        let after = grid.absolute_position();
        if scenario == "vertical" {
            assert!(
                after.y < before.y - 30.0,
                "vertical touch must scroll the page"
            );
            assert!((after.x - before.x).abs() < 1.0);
        } else {
            assert!(
                after.x < before.x - 30.0,
                "{scenario} touch must move seasons"
            );
            assert!(
                (after.y - before.y).abs() < 1.0,
                "{scenario} touch must hold the page"
            );
        }
        idle(800);
        assert!(
            picks.borrow().is_empty(),
            "{scenario} touch must not select a season"
        );
        assert!(
            ElementHandle::find_by_element_type_name(&app, "MenuSheet")
                .next()
                .is_none(),
            "drag must not open the hold menu"
        );
        let tap = LogicalPosition::new(rail.absolute_position().x + 100.0, center(&rail).y);
        touch(&app, tap, TouchPhase::Started);
        idle(150);
        touch(&app, tap, TouchPhase::Ended);
        idle(16);
        assert_eq!(
            picks.borrow().len(),
            1,
            "tap after {scenario} must select a season"
        );
        app.window().hide().unwrap();
    }
}

fn swipe(app: &nova::AppWindow, start: LogicalPosition, dx: f32, dy: f32) {
    swipe_at(app, start, dx, dy, 16);
}

/// Eight moves `step_ms` apart.
fn swipe_at(app: &nova::AppWindow, start: LogicalPosition, dx: f32, dy: f32, step_ms: u64) {
    use i_slint_core::input::TouchPhase;
    touch(app, start, TouchPhase::Started);
    idle(16);
    for step in 1..=8 {
        let part = step as f32 / 8.0;
        touch(
            app,
            LogicalPosition::new(start.x + dx * part, start.y + dy * part),
            TouchPhase::Moved,
        );
        idle(step_ms);
    }
    touch(
        app,
        LogicalPosition::new(start.x + dx, start.y + dy),
        TouchPhase::Ended,
    );
    settle(app);
}

/// Lets the slide finish, reading a position per frame so it advances.
fn settle(app: &nova::AppWindow) {
    for _ in 0..40 {
        idle(16);
        let _ = element(app, "episode_grid").absolute_position();
    }
}

/// Down, across and up within 50 ms.
fn flick(app: &nova::AppWindow, start: LogicalPosition, dx: f32, dy: f32) {
    use i_slint_core::input::TouchPhase;
    touch(app, start, TouchPhase::Started);
    for step in 1..=4 {
        idle(12);
        let part = step as f32 / 4.0;
        touch(
            app,
            LogicalPosition::new(start.x + dx * part, start.y + dy * part),
            TouchPhase::Moved,
        );
    }
    touch(
        app,
        LogicalPosition::new(start.x + dx, start.y + dy),
        TouchPhase::Ended,
    );
    settle(app);
}

/// Sideways swipes over the cards or the toolbar step through the seasons;
/// anything steeper still scrolls the page, and a tap still opens the episode.
#[test]
fn swiping_the_episode_list_steps_through_the_seasons() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "swiping_the_episode_list_steps_through_the_seasons"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, picks) = setup();
    let weak = app.as_weak();
    let picked = picks.clone();
    app.on_season_picked(move |index| {
        picked.borrow_mut().push(index);
        weak.unwrap().set_season_combo_idx(index);
    });
    let opened = Rc::new(RefCell::new(Vec::new()));
    let open = opened.clone();
    app.on_episode_picked(move |index| open.borrow_mut().push(index));

    let grid = element(&app, "episode_grid");
    let top = grid.absolute_position().y;
    let card = LogicalPosition::new(220.0, top + 100.0);

    swipe(&app, card, -120.0, 10.0);
    assert_eq!(*picks.borrow(), vec![1], "left goes to the next season");
    assert!(
        (grid.absolute_position().y - top).abs() < 1.0,
        "a sideways swipe must not scroll the page"
    );
    assert!(
        (grid.absolute_position().x - 20.0).abs() < 1.0,
        "the cards must settle back in place, not at {}",
        grid.absolute_position().x
    );

    swipe(&app, LogicalPosition::new(120.0, card.y), 120.0, -10.0);
    assert_eq!(*picks.borrow(), vec![1, 0], "right goes back");
    swipe(&app, LogicalPosition::new(120.0, card.y), 120.0, 0.0);
    assert_eq!(*picks.borrow(), vec![1, 0], "no wrap before the first");
    // As far but quick, it would be a flick, which does change the season.
    swipe_at(&app, card, -40.0, 0.0, 60);
    assert_eq!(
        *picks.borrow(),
        vec![1, 0],
        "a slow short nudge changes nothing"
    );

    let bar = element(&app, "episode_toolbar");
    let on_bar = LogicalPosition::new(
        bar.absolute_position().x + 200.0,
        bar.absolute_position().y + bar.size().height / 2.0,
    );
    swipe(&app, on_bar, -120.0, 0.0);
    assert_eq!(*picks.borrow(), vec![1, 0, 1], "the toolbar swipes too");
    // From the side margin, outside the cards.
    swipe(&app, LogicalPosition::new(350.0, card.y), -120.0, 0.0);
    assert_eq!(*picks.borrow(), vec![1, 0, 1, 2]);
    assert!(
        opened.borrow().is_empty(),
        "a swipe must not open an episode"
    );

    // A flick shorter than the page's 100 ms press hold, and one that drifts
    // further down than the page's own pan threshold.
    flick(&app, card, 120.0, 4.0);
    assert_eq!(picks.borrow().last(), Some(&1), "a quick flick counts");
    swipe(&app, card, -120.0, 40.0);
    assert_eq!(picks.borrow().last(), Some(&2), "a slanted swipe counts");
    assert!((grid.absolute_position().y - top).abs() < 1.0);
    assert!(opened.borrow().is_empty());

    let before = grid.absolute_position().y;
    swipe(&app, card, -60.0, -120.0);
    assert!(
        grid.absolute_position().y < before - 30.0,
        "a steep drag must scroll the page"
    );
    assert_eq!(picks.borrow().len(), 6);
    let before = grid.absolute_position().y;
    flick(&app, card, 5.0, -90.0);
    assert!(
        grid.absolute_position().y < before - 60.0,
        "a quick vertical flick still scrolls"
    );
    assert!(opened.borrow().is_empty());
    assert_eq!(picks.borrow().len(), 6);

    // From inside the list, the next season starts at its first card.
    swipe(&app, LogicalPosition::new(220.0, 700.0), 0.0, -500.0);
    idle(2000);
    assert!(grid.absolute_position().y < 0.0);
    swipe(&app, LogicalPosition::new(220.0, 600.0), -120.0, 0.0);
    assert_eq!(picks.borrow().last(), Some(&3));
    assert!(grid.absolute_position().y >= 0.0);

    let tap = LogicalPosition::new(220.0, 600.0);
    touch(&app, tap, i_slint_core::input::TouchPhase::Started);
    idle(150);
    touch(&app, tap, i_slint_core::input::TouchPhase::Ended);
    idle(16);
    assert_eq!(opened.borrow().len(), 1, "a tap still opens the episode");
}

/// Episodes that count how often a card asks for its row.
struct CountedRows {
    len: usize,
    reads: std::cell::Cell<usize>,
}

impl slint::Model for CountedRows {
    type Data = nova::EpisodeRow;
    fn row_count(&self) -> usize {
        self.len
    }
    fn row_data(&self, row: usize) -> Option<Self::Data> {
        (row < self.len).then(|| {
            self.reads.set(self.reads.get() + 1);
            nova::EpisodeRow {
                id: format!("tt1:2:{row}").into(),
                text: format!("Episode {}", row + 1).into(),
                ..Default::default()
            }
        })
    }
    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &()
    }
}

fn counted(len: usize) -> Rc<CountedRows> {
    Rc::new(CountedRows {
        len,
        reads: Default::default(),
    })
}

fn faces(app: &nova::AppWindow, id: &str) -> usize {
    ElementHandle::find_by_element_id(app, &format!("DetailEpisodesModule::{id}")).count()
}

/// Lookups only see what is on screen: each card's place there has its card.
fn every_card_on_screen_is_built(app: &nova::AppWindow) {
    let places = faces(app, "ep_card");
    assert!(places > 0, "no episode is on screen");
    assert_eq!(faces(app, "face"), places);
}

/// A season swipe moves cards that are already there: rebuilding them for
/// every frame made it stutter on phones.
#[test]
fn a_season_swipe_does_not_rebuild_its_cards() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_season_swipe_does_not_rebuild_its_cards"
    )) {
        return;
    }
    use i_slint_core::input::TouchPhase;
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, _) = setup();
    app.set_animations(true);
    let next = counted(12);
    app.set_episode_rows_next(next.clone().into());
    settle(&app);
    // The cards beside the page, and their row reads, once they show.
    let mut shown = None;

    let top = element(&app, "episode_grid").absolute_position().y;
    touch(
        &app,
        LogicalPosition::new(300.0, top + 100.0),
        TouchPhase::Started,
    );
    for step in 1..=20 {
        idle(16);
        touch(
            &app,
            LogicalPosition::new(300.0 - 5.0 * step as f32, top + 100.0),
            TouchPhase::Moved,
        );
        let _ = element(&app, "episode_grid").absolute_position();
        let now = (faces(&app, "neighbour_face"), next.reads.get());
        if now.0 > 0 {
            assert_eq!(*shown.get_or_insert(now), now, "the cards were built again");
        }
    }
    let ready = shown.map_or(0, |(count, _)| count);
    assert!((1..12).contains(&ready), "{ready} neighbour cards built");
    assert!(element(&app, "episode_grid").absolute_position().x < -20.0);

    // The season swiped to: only the cards near the screen are built.
    let weak = app.as_weak();
    app.on_season_picked(move |index| {
        let app = weak.unwrap();
        app.set_season_combo_idx(index);
        app.set_episode_rows(counted(50).into());
    });
    touch(
        &app,
        LogicalPosition::new(200.0, top + 100.0),
        TouchPhase::Ended,
    );
    settle(&app);
    assert_eq!(app.get_season_combo_idx(), 1);
    every_card_on_screen_is_built(&app);
    // Scrolled down, the cards there are built.
    let grid = element(&app, "episode_grid");
    let (top, height) = (grid.absolute_position().y, grid.size().height);
    for _ in 0..4 {
        swipe(&app, LogicalPosition::new(220.0, 900.0), 0.0, -800.0);
        idle(2000);
        settle(&app);
        every_card_on_screen_is_built(&app);
    }
    let grid = element(&app, "episode_grid");
    let moved = top - grid.absolute_position().y;
    assert!(moved > 1500.0, "the list only scrolled by {moved}");
    assert!((grid.size().height - height).abs() < 0.5);
}

/// The highlight and the row of seasons go along with the swipe, and carry on
/// from there when the next season takes over; a tap glides the highlight.
#[test]
fn the_season_row_follows_a_swipe_over_the_episodes() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "the_season_row_follows_a_swipe_over_the_episodes"
    )) {
        return;
    }
    use i_slint_core::input::TouchPhase;
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, _) = setup();
    let weak = app.as_weak();
    app.on_season_picked(move |index| weak.unwrap().set_season_combo_idx(index));
    app.set_season_combo_idx(3);
    app.set_animations(true);
    settle(&app);
    let frame = || element(&app, "season_frame").absolute_position().x;
    let row = || element(&app, "season_grid").absolute_position().x;
    // In the row's own terms, whatever it has scrolled by.
    let at = || frame() - row();
    let card = |n: usize| season(&app, n).absolute_position().x - row();
    let step = card(4) - card(3);
    assert!((at() - card(4)).abs() < 1.0);
    let middle = element(&app, "season_flick").absolute_position().x
        + element(&app, "season_flick").size().width / 2.0;
    let centre = || frame() + element(&app, "season_frame").size().width / 2.0;
    assert!(
        (centre() - middle).abs() < 1.0,
        "the shown season is centred"
    );

    let top = element(&app, "episode_grid").absolute_position().y;
    let finger = |x: f32| LogicalPosition::new(x, top + 100.0);
    touch(&app, finger(300.0), TouchPhase::Started);
    for n in 1..=20 {
        idle(16);
        touch(&app, finger(300.0 - 9.0 * n as f32), TouchPhase::Moved);
        let _ = frame();
    }
    let half = (at() - card(4)) / step;
    assert!((0.3..0.7).contains(&half), "the highlight is {half} over");
    let scrolled = row();

    // Released, it only goes on that way, also across the landing.
    touch(&app, finger(120.0), TouchPhase::Ended);
    let mut last = at();
    for _ in 0..60 {
        idle(16);
        let now = at();
        assert!(now > last - 1.0, "the highlight went back: {last} {now}");
        assert!(
            now - last < step / 2.0,
            "the highlight jumped: {last} {now}"
        );
        last = now;
    }
    assert_eq!(app.get_season_combo_idx(), 4);
    assert!((last - card(5)).abs() < 1.0);
    assert!(row() < scrolled - 10.0, "the row scrolls along");
    assert!((centre() - middle).abs() < 1.0);

    let tap = center(&season(&app, 4));
    touch(&app, tap, TouchPhase::Started);
    idle(150);
    touch(&app, tap, TouchPhase::Ended);
    let (from, mut between) = (last, false);
    for _ in 0..40 {
        idle(16);
        between |= at() < from - 10.0 && at() > card(4) + 10.0;
    }
    assert!(between, "a pick glides over");
    assert!((at() - card(4)).abs() < 1.0);

    // Without animations the row and the highlight are there at once.
    app.global::<nova::Anim>().set_enabled(false);
    app.set_season_combo_idx(5);
    idle(16);
    assert!((at() - card(6)).abs() < 1.0);
    assert!((centre() - middle).abs() < 1.0);
}
