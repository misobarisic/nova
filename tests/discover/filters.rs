//! Discover's category row, Filters sheet and its chips, by tap, key and swipe.
use i_slint_backend_testing::ElementHandle;
use slint::{
    ComponentHandle, LogicalPosition, SharedString, VecModel,
    platform::{Key, PointerEventButton, WindowEvent},
};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn frames(count: usize) {
    for _ in 0..count {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    }
}

fn names(values: &[&str]) -> slint::ModelRc<SharedString> {
    let values: Vec<SharedString> = values.iter().map(|value| (*value).into()).collect();
    Rc::new(VecModel::from(values)).into()
}

fn find(app: &nova::AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(app, label).next()
}

fn tap(app: &nova::AppWindow, label: &str) {
    find(app, label)
        .unwrap_or_else(|| panic!("no {label}"))
        .mock_single_click(PointerEventButton::Left);
    frames(30);
}

fn key(app: &nova::AppWindow, key: Key) {
    let text: SharedString = key.into();
    let window = app.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    frames(30);
}

fn swipe(app: &nova::AppWindow, x: f32, step: f32) {
    let button = PointerEventButton::Left;
    let at = |n: usize| LogicalPosition::new(x + step * n as f32, 560.0 + n as f32);
    let window = app.window();
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at(0),
        button,
    });
    for n in 1..=12 {
        frames(1);
        window.dispatch_event(WindowEvent::PointerMoved { position: at(n) });
    }
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at(12),
        button,
    });
    frames(50);
}

type Picks = Rc<RefCell<Vec<String>>>;

fn browse(width: u32) -> (nova::AppWindow, Picks) {
    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(width, 844));
    app.set_touch_menus(width < 600);
    app.set_discover_scroll_page(width < 600);
    app.set_show_home(false);
    app.set_addon_names(names(&["All addons", "Cinemeta", "Movie charts"]));
    app.set_type_names(names(&["Movies", "Series", "Anime"]));
    app.set_catalog_names(names(&["Popular", "Top rated"]));
    app.set_genre_names(names(&["All genres", "Action", "Drama"]));
    app.set_addon_combo_idx(0);
    app.set_type_combo_idx(0);
    app.set_catalog_combo_idx(0);
    app.set_genre_combo_idx(0);
    let cards = (0..4).map(|i| nova::MediaCard {
        id: format!("id{i}").into(),
        title: format!("Title {i}").into(),
        ..Default::default()
    });
    app.set_catalog(Rc::new(VecModel::from(cards.collect::<Vec<_>>())).into());
    let picks = Picks::default();
    let log = picks.clone();
    app.on_addon_picked(move |name| log.borrow_mut().push(name.into()));
    let log = picks.clone();
    app.on_type_picked(move |name| log.borrow_mut().push(name.into()));
    let log = picks.clone();
    app.on_genre_picked(move |name| log.borrow_mut().push(name.into()));
    app.window().show().unwrap();
    frames(40);
    (app, picks)
}

#[test]
fn the_sheet_sets_filters_and_chips_drop_them() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::the_sheet_sets_filters_and_chips_drop_them"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    for width in [360, 1200] {
        let (app, picks) = browse(width);
        assert!(find(&app, "Action").is_none(), "genres wait in the sheet");
        tap(&app, "Filters");
        tap(&app, "Drama");
        tap(&app, "Movie charts");
        assert_eq!(*picks.borrow(), ["Drama", "Movie charts"], "{width}");
        assert_eq!(app.get_genre_combo_idx(), 2);
        tap(&app, "Show titles");
        assert!(find(&app, "Action").is_none(), "the sheet is closed");
        assert!(find(&app, "Filters, 2 on").is_some());
        for label in ["Catalog", "Filters, 2 on", "Remove filter Drama"] {
            let control = find(&app, label).unwrap();
            let right = control.absolute_position().x + control.size().width;
            assert!(right <= width as f32 - 18.0, "{label} ends at {right}");
        }
        tap(&app, "Remove filter Drama");
        assert_eq!(app.get_genre_combo_idx(), 0);
        tap(&app, "Clear filters");
        assert_eq!(app.get_addon_combo_idx(), 0);
        assert!(find(&app, "Clear filters").is_none());
        assert_eq!(picks.borrow()[2..], ["All genres", "All addons"]);
        app.hide().unwrap();
    }
}

#[test]
fn swipes_and_taps_step_through_the_types() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::swipes_and_taps_step_through_the_types"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, picks) = browse(390);
    for (case, x, step, expected) in [
        ("next", 330.0, -15.0, Some("Series")),
        ("from the right edge", 386.0, -20.0, Some("Anime")),
        ("nothing after the last", 330.0, -15.0, None),
        ("back from the left edge", 4.0, 20.0, Some("Series")),
    ] {
        picks.borrow_mut().clear();
        swipe(&app, x, step);
        let picked = picks.borrow().first().cloned();
        assert_eq!(picked.as_deref(), expected, "{case}");
        let card = find(&app, "Title 0").expect("the grid is back");
        assert!((card.absolute_position().x - 18.0).abs() < 1.0, "{case}");
    }
    picks.borrow_mut().clear();
    tap(&app, "Movies");
    assert_eq!(*picks.borrow(), ["Movies"]);
    assert_eq!(app.get_type_combo_idx(), 0);
    // The rows of the type just left never show under the new one's name.
    app.on_type_picked({
        let weak = app.as_weak();
        let picks = picks.clone();
        move |label| {
            picks.borrow_mut().push(label.into());
            weak.unwrap().set_loading_more(true)
        }
    });
    tap(&app, "Anime");
    assert!(find(&app, "Title 0").is_none());
    // A list that is still fetched does not hold up the next swipes.
    picks.borrow_mut().clear();
    swipe(&app, 60.0, 15.0);
    swipe(&app, 4.0, 20.0);
    swipe(&app, 330.0, -15.0);
    assert_eq!(*picks.borrow(), ["Series", "Movies", "Series"]);
    assert_eq!(app.get_type_combo_idx(), 1);
    assert!(find(&app, "Title 0").is_none(), "still fetching");
    app.set_loading_more(false);
    frames(5);
    assert!(find(&app, "Title 0").is_some());
}

#[test]
fn the_keyboard_reaches_every_filter() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::the_keyboard_reaches_every_filter"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, picks) = browse(1200);
    app.set_discover_kb_zone(2);
    app.set_discover_kb_ctl(3);
    app.global::<nova::DiscoverBridge>().invoke_focus_shell();
    key(&app, Key::DownArrow);
    key(&app, Key::RightArrow);
    assert_eq!(*picks.borrow(), ["Series"]);
    key(&app, Key::DownArrow);
    key(&app, Key::RightArrow);
    assert_eq!(app.get_catalog_combo_idx(), 1);
    key(&app, Key::DownArrow);
    key(&app, Key::Return);
    assert!(find(&app, "Action").is_some(), "the sheet is open");
    key(&app, Key::RightArrow);
    key(&app, Key::Return);
    assert_eq!(app.get_genre_combo_idx(), 2);
    key(&app, Key::DownArrow);
    key(&app, Key::Return);
    assert_eq!(app.get_addon_combo_idx(), 1);
    key(&app, Key::Return);
    assert_eq!(app.get_addon_combo_idx(), 0, "again takes it off");
    key(&app, Key::Escape);
    assert!(find(&app, "Action").is_none(), "the sheet is closed");
    key(&app, Key::DownArrow);
    assert_eq!(app.get_discover_kb_zone(), 3, "then the titles");
    key(&app, Key::UpArrow);
    assert_eq!(app.get_discover_kb_ctl(), 2, "and back to Filters");
}

#[test]
fn search_places_are_a_row_with_their_counts() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::search_places_are_a_row_with_their_counts"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, _) = browse(390);
    app.set_search_type_names(names(&["All types", "movie"]));
    app.set_search_genre_names(names(&["All genres", "Drama"]));
    app.set_discover_search_filters_open(true);
    app.set_discover_search_open(true);
    app.global::<nova::DiscoverBridge>()
        .set_search_scope_counts(Rc::new(VecModel::from(vec![31, 18, 6, 4, 2, 0])).into());
    let scopes = Rc::new(RefCell::new(Vec::new()));
    let log = scopes.clone();
    app.on_search_scope_picked(move |scope| log.borrow_mut().push(scope));
    frames(40);
    assert!(find(&app, "Filters").is_some());
    tap(&app, "Library, 6 titles");
    assert_eq!(*scopes.borrow(), [2]);
    assert!(find(&app, "Filters").is_none(), "only catalogs have them");
    swipe(&app, 330.0, -15.0);
    assert_eq!(*scopes.borrow(), [2, 3]);
}

/// Typing changes the numbers with every letter; the names stay where they are.
#[test]
fn search_places_stay_put_while_their_counts_change() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::search_places_stay_put_while_their_counts_change"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, _) = browse(390);
    app.set_discover_search_open(true);
    let bridge = app.global::<nova::DiscoverBridge>();
    let show = |counts: [i32; 6], stale: bool| {
        bridge.set_search_scope_counts(Rc::new(VecModel::from(counts.to_vec())).into());
        bridge.set_search_scope_stale(Rc::new(VecModel::from(vec![stale; 6])).into());
        frames(40);
    };
    let places = || {
        ElementHandle::find_by_element_id(&app, "CategoryRow::tab")
            .map(|tab| (tab.absolute_position().x, tab.size().width))
            .collect::<Vec<_>>()
    };
    show([-1; 6], true);
    let before = places();
    assert!(before.len() >= 4, "names on screen: {before:?}");
    show([31, 18, 6, 4, 2, 0], false);
    assert_eq!(places(), before);
    show([31, 18, 6, 4, 2, 0], true);
    assert_eq!(places(), before);
    show([1240, 1100, 124, 9, 0, 16], false);
    assert_eq!(places(), before);
    assert!(
        find(&app, "Library, 124 titles").is_some(),
        "the badge says 99+, a screen reader the number"
    );
}
