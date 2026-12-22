//! Sideways swipes over My Library step through the categories, also when
//! they are quicker than the list's hold on a press or start on the strips
//! along the screen edges (`vendor/i-slint-core/NOVA_PATCH.md`).
use i_slint_backend_testing::ElementHandle;
use slint::{
    ComponentHandle, LogicalPosition, VecModel,
    platform::{PointerEventButton, WindowEvent},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

fn frames(app: &nova::AppWindow, count: usize) {
    for _ in 0..count {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
        for element in ElementHandle::find_by_element_id(app, "LibraryPage::library_content") {
            let _ = (element.size(), element.absolute_position());
        }
    }
}

fn swipe(app: &nova::AppWindow, x: f32, step: f32, steps: usize) {
    let button = PointerEventButton::Left;
    let at = |n: usize| LogicalPosition::new(x + step * n as f32, 500.0 + n as f32);
    let window = app.window();
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at(0),
        button,
    });
    for n in 1..=steps {
        frames(app, 1);
        window.dispatch_event(WindowEvent::PointerMoved { position: at(n) });
    }
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at(steps),
        button,
    });
    frames(app, 40);
}

#[test]
fn quick_and_edge_swipes_change_the_category() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "quick_and_edge_swipes_change_the_category"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_touch_menus(true);
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_library_category_names(
        Rc::new(VecModel::from(vec!["Watching".into(), "Completed".into()])).into(),
    );
    app.set_library(
        Rc::new(VecModel::from(
            (0..60)
                .map(|i| nova::MediaCard {
                    id: format!("id{i}").into(),
                    title: format!("Title {i}").into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    let picked = Rc::new(RefCell::new(Vec::new()));
    app.on_library_filter_picked({
        let (picked, weak) = (picked.clone(), app.as_weak());
        move |name| {
            picked.borrow_mut().push(name.to_string());
            weak.unwrap().set_library_filter_category(name);
        }
    });
    let opened = Rc::new(Cell::new(0));
    app.on_library_item_picked({
        let opened = opened.clone();
        move |_| opened.set(opened.get() + 1)
    });
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.window().show().unwrap();
    frames(&app, 30);
    for (case, x, step, steps, expected) in [
        ("a drag", 330.0, -15.0, 12, "Watching"),
        ("a 48 ms flick", 300.0, -30.0, 3, "Completed"),
        ("a flick back", 90.0, 30.0, 3, "Watching"),
        ("from the right edge", 386.0, -20.0, 12, "Completed"),
        ("from the left edge", 4.0, 20.0, 12, "Watching"),
        ("a flick from the edge", 386.0, -30.0, 3, "Completed"),
    ] {
        picked.borrow_mut().clear();
        swipe(&app, x, step, steps);
        assert_eq!(*picked.borrow(), [expected], "{case}");
    }
    assert_eq!(opened.get(), 0, "a flick is not a tap");

    // An empty category, and the space under a single title.
    for (case, titles) in [("empty", 0), ("one title", 1)] {
        app.set_library(Rc::new(VecModel::from(vec![nova::MediaCard::default(); titles])).into());
        frames(&app, 30);
        picked.borrow_mut().clear();
        swipe(&app, 90.0, 15.0, 12);
        swipe(&app, 330.0, -15.0, 12);
        assert_eq!(*picked.borrow(), ["Watching", "Completed"], "{case}");
    }
    assert_eq!(opened.get(), 0);
}

/// The shown grid's left edge, or that of the page swiped in while it is held.
fn page_x(app: &nova::AppWindow) -> Option<f32> {
    let left = |element: ElementHandle| element.absolute_position().x;
    ElementHandle::find_by_element_id(app, "LibraryPage::library_content")
        .next()
        .map(left)
        .or_else(|| {
            ElementHandle::find_by_element_type_name(app, "LibraryPagerPage")
                .map(left)
                .min_by(|a, b| a.abs().total_cmp(&b.abs()))
        })
}

#[test]
fn a_released_page_goes_on_at_the_finger_speed() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_released_page_goes_on_at_the_finger_speed"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_touch_menus(true);
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_library_category_names(
        Rc::new(VecModel::from(vec!["Watching".into(), "Completed".into()])).into(),
    );
    let cards = |tag: &str| -> slint::ModelRc<nova::MediaCard> {
        Rc::new(VecModel::from(
            (0..30)
                .map(|i| nova::MediaCard {
                    id: format!("{tag}{i}").into(),
                    title: format!("{tag} {i}").into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into()
    };
    app.set_library(cards("all"));
    app.global::<nova::LibraryBridge>()
        .set_library_next(cards("watching"));
    app.on_library_filter_picked({
        let weak = app.as_weak();
        move |name| {
            let app = weak.unwrap();
            app.set_library_view_loading(true);
            app.set_library_filter_category(name);
        }
    });
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.window().show().unwrap();
    frames(&app, 60);
    let rest = page_x(&app).unwrap();
    let button = PointerEventButton::Left;
    let at = |x: f32| LogicalPosition::new(x, 500.0);
    let window = app.window();
    // Slowly enough that the old fixed-time slide leapt ahead of the finger.
    let step = 10.0;
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at(330.0),
        button,
    });
    for n in 1..=10 {
        frames(&app, 1);
        window.dispatch_event(WindowEvent::PointerMoved {
            position: at(330.0 - step * n as f32),
        });
    }
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at(230.0),
        button,
    });
    let released = page_x(&app).unwrap();
    assert!(
        (released - rest + 100.0).abs() < 1.0,
        "it is where the finger left it"
    );
    let mut trace = vec![released];
    let mut landed_at = None;
    for n in 0..60 {
        frames(&app, 1);
        if landed_at.is_none() && app.get_library_view_loading() {
            landed_at = Some(n);
        }
        // The category's own grid arrives a little later.
        if landed_at.is_some_and(|landed| n == landed + 3) {
            app.set_library(cards("watching"));
            app.set_library_view_loading(false);
        }
        trace.extend(page_x(&app));
    }
    assert_eq!(app.get_library_filter_category(), "Watching");
    let landed_at = landed_at.expect("the category switched");
    assert!(
        landed_at < 25,
        "without waiting for the last pixels: {landed_at}"
    );
    // Leftwards all the way, apart from the one step where the next page takes
    // the current one's place.
    let moves: Vec<f32> = trace.windows(2).map(|pair| pair[0] - pair[1]).collect();
    assert!(
        moves[0] > step * 0.8,
        "no pause after the finger: {moves:?}"
    );
    assert!(moves[0] < step * 3.0, "and no leap: {moves:?}");
    let back = moves.iter().filter(|step| **step < -0.01).count();
    assert!(back <= 1, "it never turns round: {trace:?}");
    assert!(
        moves.iter().filter(|step| **step > 0.3).count() >= 18,
        "and it settles over enough frames: {moves:?}"
    );
    assert!(
        (trace.last().unwrap() - rest).abs() < 0.5,
        "in its place: {trace:?}"
    );
}
