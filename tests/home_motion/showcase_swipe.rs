//! The Home showcase responds to horizontal swipes without changing the
//! Continue Watching / Upcoming rails.

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition};
use std::cell::RefCell;
use std::rc::Rc;

fn after(ms: u64, body: impl FnOnce() + 'static) {
    slint::Timer::single_shot(std::time::Duration::from_millis(ms), body);
}

fn press(app: &nova::AppWindow, position: LogicalPosition) {
    let _ = app
        .window()
        .dispatch_event_with_result(slint::platform::WindowEvent::PointerPressed {
            position,
            button: slint::platform::PointerEventButton::Left,
        });
}

fn moved(app: &nova::AppWindow, position: LogicalPosition) {
    let _ = app
        .window()
        .dispatch_event_with_result(slint::platform::WindowEvent::PointerMoved { position });
}

fn release(app: &nova::AppWindow, position: LogicalPosition) {
    let _ =
        app.window()
            .dispatch_event_with_result(slint::platform::WindowEvent::PointerReleased {
                position,
                button: slint::platform::PointerEventButton::Left,
            });
}

#[test]
fn home_showcase_swipes_between_titles() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "home_showcase_swipes_between_titles"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_system_time();

    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(360, 800));
    app.window().show().unwrap();
    app.set_show_home(true);
    app.set_home_featured_title("Showcase title".into());
    app.set_home_featured_count(3);

    let steps = Rc::new(RefCell::new(Vec::new()));
    let captured = steps.clone();
    app.on_home_featured_step(move |delta| captured.borrow_mut().push(delta));

    let picks = Rc::new(RefCell::new(0));
    let captured = picks.clone();
    app.on_home_featured_picked(move || *captured.borrow_mut() += 1);
    let watches = Rc::new(RefCell::new(0));
    let captured = watches.clone();
    app.on_home_featured_watch_now(move || *captured.borrow_mut() += 1);

    let weak = app.as_weak();
    after(80, move || {
        let app = weak.upgrade().unwrap();
        let center = LogicalPosition::new(180.0, 170.0);
        press(&app, center);
        for x in [160.0, 135.0, 110.0, 80.0] {
            moved(&app, LogicalPosition::new(x, center.y));
        }
        release(&app, LogicalPosition::new(80.0, center.y));

        let center = LogicalPosition::new(180.0, 170.0);
        press(&app, center);
        for x in [200.0, 225.0, 250.0, 280.0] {
            moved(&app, LogicalPosition::new(x, center.y));
        }
        release(&app, LogicalPosition::new(280.0, center.y));

        assert_eq!(*steps.borrow(), vec![1, -1]);
        assert_eq!(*picks.borrow(), 0, "swipes must not open banner details");

        // A vertical drag also must not become a stationary banner tap.
        press(&app, center);
        moved(&app, LogicalPosition::new(center.x, center.y - 50.0));
        release(&app, LogicalPosition::new(center.x, center.y - 50.0));
        assert_eq!(*picks.borrow(), 0);
        press(&app, center);
        release(&app, center);
        assert_eq!(*picks.borrow(), 1, "a stationary banner tap opens details");

        let tap_control = |label: &str| {
            let e = ElementHandle::find_by_accessible_label(&app, label)
                .next()
                .unwrap();
            let p = e.absolute_position();
            let size = e.size();
            let p = LogicalPosition::new(p.x + size.width / 2.0, p.y + size.height / 2.0);
            press(&app, p);
            release(&app, p);
        };
        tap_control("Start");
        assert_eq!(*watches.borrow(), 1);
        assert_eq!(*picks.borrow(), 1, "playback must not also open details");
        tap_control("Next featured title");
        tap_control("Previous featured title");
        assert_eq!(*steps.borrow(), vec![1, -1, 1, -1]);
        assert_eq!(*picks.borrow(), 1, "paging must not open details");
        slint::quit_event_loop().unwrap();
    });

    slint::run_event_loop().unwrap();
}

/// A swipe fades the title into its neighbour as far as the finger went; both
/// only drift, and the finger lifting changes nothing abruptly.
#[test]
fn a_swipe_fades_into_the_neighbour_under_the_finger() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_swipe_fades_into_the_neighbour_under_the_finger"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let frames = |count: usize| {
        for _ in 0..count {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(16));
        }
    };
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(true);
    app.set_anim_transitions(true);
    app.window().set_size(slint::PhysicalSize::new(360, 800));
    app.window().show().unwrap();
    app.set_show_home(true);
    app.set_home_featured_title("Title 0".into());
    app.set_home_featured_count(3);
    app.set_home_featured_revision(1);
    let bridge = app.global::<nova::HomeBridge>();
    let slide = |title: &str| nova::FeaturedSlideData {
        title: title.into(),
        ..Default::default()
    };
    bridge.set_featured_next(slide("Title 1"));
    bridge.set_featured_prev(slide("Title 2"));
    let weak = app.as_weak();
    app.on_home_featured_step(move |delta| {
        let app = weak.unwrap();
        let index = (app.get_home_featured_index() + delta).rem_euclid(3);
        app.set_home_featured_title(format!("Title {index}").into());
        app.set_home_featured_index(index);
        app.set_home_featured_revision(app.get_home_featured_revision() + 1);
    });
    frames(40);
    // How strongly a title shows, and where its caption is.
    let title = |name: &str| {
        ElementHandle::find_by_accessible_label(&app, name)
            .filter(|text| text.absolute_position().y < 400.0)
            .map(|text| (text.computed_opacity(), text.absolute_position().x))
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .filter(|(opacity, _)| *opacity > 0.0)
    };
    let picture = |name: &str| {
        ElementHandle::find_by_element_id(&app, &format!("FeaturedShowcase::{name}"))
            .next()
            .map(|picture| (picture.absolute_position().x, picture.size().width))
    };
    let (_, home) = title("Title 0").expect("the title at rest");
    assert_eq!(title("Title 1"), None);
    assert_eq!(picture("side_picture"), None);
    let rest = picture("shown_picture").unwrap();

    let y = 170.0;
    press(&app, LogicalPosition::new(300.0, y));
    for step in 1..=10 {
        frames(1);
        moved(&app, LogicalPosition::new(300.0 - 15.0 * step as f32, y));
    }
    frames(1);
    // The finger took it 140 px of 360 (150 less the 10 px threshold).
    let turned = 140.0 / 360.0;
    let (leaving, at) = title("Title 0").unwrap();
    assert!((leaving - (1.0 - turned)).abs() < 0.02, "{leaving}");
    assert!((home - at - 140.0 * 0.18).abs() < 1.5, "{home} to {at}");
    let (coming, _) = title("Title 1").expect("the next title comes in");
    assert!((coming - turned).abs() < 0.02, "{coming}");
    for name in ["shown_picture", "side_picture"] {
        let (x, width) = picture(name).unwrap();
        assert!(
            x <= rest.0 + 0.5 && x + width >= rest.0 + rest.1 - 0.5,
            "{name} covers the banner: {x} {width}"
        );
    }
    release(&app, LogicalPosition::new(150.0, y));
    let mut last = coming;
    for _ in 0..80 {
        frames(1);
        let (now, _) = title("Title 1").expect("the next title stays");
        assert!(
            now >= last - 0.02 && now - last < 0.3,
            "it jumped from {last} to {now}"
        );
        last = now;
    }
    assert_eq!(app.get_home_featured_index(), 1);
    assert!((last - 1.0).abs() < 0.001, "{last}");
    assert_eq!(title("Title 0"), None);
    assert_eq!(picture("side_picture"), None);
    assert_eq!(picture("shown_picture"), Some(rest));
}

/// A finger landing again starts from the title at rest: where the last swipe
/// ended, or the last scroll of the page began, does not count towards it.
#[test]
fn a_new_touch_does_not_continue_from_the_last_one() {
    use i_slint_core::input::TouchPhase;
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_new_touch_does_not_continue_from_the_last_one"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let frames = |count: usize| {
        for _ in 0..count {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(16));
        }
    };
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(true);
    app.set_anim_transitions(true);
    app.set_touch_menus(true);
    app.window().set_size(slint::PhysicalSize::new(360, 640));
    app.window().show().unwrap();
    app.set_show_home(true);
    let rows: Vec<nova::ContinueRow> = (0..10)
        .map(|i| nova::ContinueRow {
            id: format!("s{i}").into(),
            title: format!("Show {i}").into(),
            ..Default::default()
        })
        .collect();
    app.set_home_continue(Rc::new(slint::VecModel::from(rows)).into());
    app.set_home_featured_title("Title 0".into());
    app.set_home_featured_count(3);
    app.set_home_featured_revision(1);
    let bridge = app.global::<nova::HomeBridge>();
    for (name, set) in [("Title 1", true), ("Title 2", false)] {
        let slide = nova::FeaturedSlideData {
            title: name.into(),
            ..Default::default()
        };
        if set {
            bridge.set_featured_next(slide);
        } else {
            bridge.set_featured_prev(slide);
        }
    }
    frames(40);
    let touch = |x: f32, y: f32, phase: TouchPhase| {
        app.window()
            .dispatch_event(slint::platform::WindowEvent::internal(
                slint::platform::InternalEvent::Touch {
                    id: 0,
                    position: i_slint_core::lengths::LogicalPoint::new(x, y),
                    phase,
                    event_time: None,
                    history: Default::default(),
                },
            ));
    };
    // The banner's picture stays put unless a swipe takes it.
    let at_rest = || {
        ElementHandle::find_by_element_id(&app, "FeaturedShowcase::side_picture")
            .next()
            .is_none()
    };
    let lands_at_rest = |x: f32, after: &str| {
        touch(x, 170.0, TouchPhase::Started);
        // The page still holds the press back; only the moves come through.
        for step in 1..=3 {
            frames(1);
            touch(x - 2.0 * step as f32, 170.0, TouchPhase::Moved);
            assert!(at_rest(), "{after}: faded by a finger that hardly moved");
        }
        frames(8);
        assert!(at_rest(), "{after}: once the press is through");
        for step in 1..=6 {
            frames(1);
            touch(x - 6.0 - 5.0 * step as f32, 170.0, TouchPhase::Moved);
        }
        assert!(!at_rest(), "{after}: the swipe itself still works");
        touch(x - 36.0, 170.0, TouchPhase::Ended);
        frames(60);
        assert!(at_rest(), "{after}: back in place");
    };

    touch(60.0, 170.0, TouchPhase::Started);
    for step in 1..=20 {
        frames(1);
        touch(60.0 + 10.0 * step as f32, 170.0, TouchPhase::Moved);
    }
    frames(10);
    touch(260.0, 170.0, TouchPhase::Ended);
    frames(60);
    lands_at_rest(150.0, "after a swipe");

    let place = || {
        ElementHandle::find_by_element_id(&app, "FeaturedShowcase::shown_picture")
            .next()
            .unwrap()
            .absolute_position()
            .y
    };
    let top = place();
    touch(300.0, 240.0, TouchPhase::Started);
    for step in 1..=10 {
        frames(1);
        touch(300.0, 240.0 - 6.0 * step as f32, TouchPhase::Moved);
    }
    frames(10);
    touch(300.0, 180.0, TouchPhase::Ended);
    frames(60);
    assert!(place() < top - 20.0, "the page scrolled");
    lands_at_rest(150.0, "after a scroll");

    // A swipe that turns into a scroll gives the title its place back.
    touch(200.0, 170.0, TouchPhase::Started);
    frames(8);
    for step in 1..=5 {
        frames(1);
        touch(200.0 - 8.0 * step as f32, 170.0, TouchPhase::Moved);
    }
    assert!(!at_rest());
    for step in 1..=10 {
        frames(1);
        touch(160.0, 170.0 - 10.0 * step as f32, TouchPhase::Moved);
    }
    frames(60);
    assert!(at_rest(), "a turned swipe left the banner half faded");
    touch(160.0, 70.0, TouchPhase::Ended);
}
