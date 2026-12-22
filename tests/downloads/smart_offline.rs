//! Covered download controls stay inert while the offline management page owns input.
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::{ComponentHandle, LogicalPosition, Model, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

fn settle(app: &nova::AppWindow) {
    for _ in 0..8 {
        for element in ElementQuery::from_root(app)
            .match_predicate(|_| true)
            .find_all()
        {
            let _ = (element.size(), element.absolute_position());
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    }
}

#[test]
fn smart_downloads_animates_both_directions_with_header_back() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::smart_downloads_animates_both_directions_with_header_back"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    for (width, tv) in [(390., false), (1280., false), (1920., true)] {
        for (enabled, transitions) in [(true, true), (false, true), (true, false)] {
            let app = nova::AppWindow::new().unwrap();
            app.global::<nova::InterfaceStyle>().set_tv(tv);
            let anim = app.global::<nova::Anim>();
            anim.set_enabled(enabled);
            anim.set_transitions(transitions);
            app.set_show_home(false);
            app.set_show_downloads(true);
            app.window().set_size(slint::LogicalSize::new(width, 1080.));
            app.show().unwrap();
            settle(&app);
            let offline = app.global::<nova::OfflineBridge>();
            let weak = app.as_weak();
            offline.on_closed(move || {
                weak.upgrade()
                    .unwrap()
                    .global::<nova::OfflineBridge>()
                    .set_opened(false);
            });
            let underlay =
                ElementHandle::find_by_element_id(&app, "DownloadsPage::downloads_layer")
                    .next()
                    .expect("retained Downloads list");
            let underlay_origin = underlay.absolute_position().x;
            offline.set_opened(true);
            let panel = ElementHandle::find_by_element_id(&app, "SmartDownloads::panel")
                .next()
                .expect("retained Smart downloads content");
            // Keep the handles so the final hidden frame remains measurable.
            let sample = || {
                (
                    panel.absolute_position().x,
                    panel.computed_opacity(),
                    underlay.absolute_position().x,
                    underlay.computed_opacity(),
                )
            };
            let advance = |millis| {
                for _ in 0..millis {
                    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
                    let _ = sample();
                }
            };
            let _ = sample();
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
            let start = sample();
            advance(90);
            let middle = sample();
            advance(220);
            let end = sample();
            if enabled && transitions {
                assert!(start.0 > middle.0 && middle.0 > end.0, "entry slide");
                assert!(start.1 < middle.1 && middle.1 < end.1, "entry fade");
                // Reader's short push: the page slides in over 48px, sampled
                // one frame into the animation.
                assert!(
                    start.0 - end.0 > 40. && start.0 - end.0 <= 48.5,
                    "the submenu slides in over 48px, moved {}",
                    start.0 - end.0
                );
                assert!(
                    start.2 > middle.2 && middle.2 > end.2,
                    "Downloads pushes left"
                );
                assert!(
                    start.3 > middle.3 && middle.3 > end.3,
                    "Downloads fades out"
                );
                assert!(
                    (end.2 - underlay_origin + 24.).abs() < 0.5,
                    "Downloads eases back by the standard 24px"
                );
            } else {
                assert!(
                    (start.0 - end.0).abs() < 0.1 && start.1 > 0.99,
                    "disabled entry: width={width}, enabled={enabled}, transitions={transitions}: {start:?} -> {end:?}"
                );
            }
            let header = ElementHandle::find_by_element_id(&app, "SmartDownloads::header")
                .next()
                .unwrap();
            let back = header
                .query_descendants()
                .match_type_name("SettingsBackButton")
                .find_all()
                .pop()
                .expect("shared chevron button inside header");
            let p = back.absolute_position();
            let size = back.size();
            assert_eq!(size.width, if tv { 56. } else { 44. });
            assert!(p.y < header.absolute_position().y + header.size().height);
            assert!(
                header
                    .query_descendants()
                    .match_type_name("PillButton")
                    .find_all()
                    .is_empty(),
                "Back is a header chevron, not a separate text pill"
            );
            let position = LogicalPosition::new(p.x + size.width / 2., p.y + size.height / 2.);
            for event in [
                slint::platform::WindowEvent::PointerPressed {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                },
                slint::platform::WindowEvent::PointerReleased {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                },
            ] {
                app.window().dispatch_event(event);
            }
            assert!(!offline.get_opened(), "header Back closes the submenu");
            let _ = sample();
            if enabled && transitions {
                assert!(offline.get_visual_retained(), "retain the return animation");
                app.set_system_back_request(app.get_system_back_request() + 1);
                assert!(app.get_show_downloads(), "repeated Back stays on Downloads");
                advance(90);
                let returning = sample();
                assert!(returning.0 > end.0 && returning.1 < end.1);
                assert!(
                    returning.2 > end.2 && returning.3 > end.3,
                    "Downloads returns with the submenu"
                );
                // Reopening reverses the retained panel rather than resetting it.
                offline.set_opened(true);
                let reopened = sample();
                assert!((reopened.0 - returning.0).abs() < 0.1);
                advance(300);
                app.set_system_back_request(app.get_system_back_request() + 1);
                let _ = sample();
                advance(300);
                assert!(!offline.get_visual_retained(), "animated return completes");
                offline.set_opened(true);
                let _ = sample();
                advance(100);
                offline.set_opened(false);
                let _ = sample();
                advance(40);
                anim.set_enabled(false);
                let _ = sample();
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
                assert!(
                    !offline.get_visual_retained(),
                    "master-off ends the return immediately"
                );
            }
            advance(300);
            assert!(
                !offline.get_visual_retained(),
                "return releases the overlay"
            );
            assert!(app.get_show_downloads());
            offline.set_opened(true);
            let _ = sample();
            app.set_show_downloads(false);
            settle(&app);
            assert!(
                !offline.get_visual_retained(),
                "navigation clears the Back guard"
            );
        }
    }
}

#[test]
fn smart_downloads_blocks_covered_actions_and_back_closes_only_one_layer() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "smart_downloads_blocks_covered_actions_and_back_closes_only_one_layer"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.set_show_home(false);
    app.set_show_downloads(true);
    app.set_downloads_page_counts(Rc::new(VecModel::from(vec![0, 0, 0, 0])).into());
    app.window().set_size(slint::LogicalSize::new(420.0, 840.0));
    let sorted = ElementHandle::find_by_accessible_label(&app, "Newest first")
        .next()
        .expect("underlying Downloads sort control");
    let position = sorted.absolute_position();
    let size = sorted.size();
    let sorts = Rc::new(Cell::new(0));
    let seen = sorts.clone();
    app.on_downloads_page_sort_changed(move |_| seen.set(seen.get() + 1));
    let offline = app.global::<nova::OfflineBridge>();
    offline.set_opened(true);
    settle(&app);
    let _ = ElementHandle::find_by_element_type_name(&app, "SmartDownloads")
        .next()
        .expect("offline page mounted")
        .size();
    let point = LogicalPosition::new(
        position.x + size.width / 2.0,
        position.y + size.height / 2.0,
    );
    for event in [
        slint::platform::WindowEvent::PointerPressed {
            position: point,
            button: slint::platform::PointerEventButton::Left,
        },
        slint::platform::WindowEvent::PointerReleased {
            position: point,
            button: slint::platform::PointerEventButton::Left,
        },
    ] {
        app.window().dispatch_event(event);
    }
    settle(&app);
    assert_eq!(
        sorts.get(),
        0,
        "covered download sort must not receive taps"
    );
    let weak = app.as_weak();
    offline.on_closed(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<nova::OfflineBridge>().set_opened(false);
        }
    });
    app.set_system_back_request(app.get_system_back_request() + 1);
    settle(&app);
    assert!(!app.global::<nova::OfflineBridge>().get_opened());
    assert!(app.get_show_downloads());
    assert_eq!(
        app.global::<nova::OfflineBridge>().get_rows().row_count(),
        0
    );
}

fn click(app: &nova::AppWindow, label: &str) {
    // The last one is on the page in front.
    let element = ElementHandle::find_by_accessible_label(app, label)
        .last()
        .unwrap_or_else(|| panic!("missing {label:?}"));
    assert!(element.size().height >= 44., "{label} is a finger target");
    element.mock_single_click(slint::platform::PointerEventButton::Left);
    settle(app);
}
fn shows(app: &nova::AppWindow, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(app, label)
        .next()
        .is_some()
}
fn key(app: &nova::AppWindow, code: slint::platform::Key) {
    let text: slint::SharedString = code.into();
    for event in [
        slint::platform::WindowEvent::KeyPressed { text: text.clone() },
        slint::platform::WindowEvent::KeyReleased { text },
    ] {
        app.window().dispatch_event(event);
    }
    settle(app);
}

/// Two shows: one downloads and has more in line, the other lacks a source.
fn open_with_shows(tv: bool, width: f32, height: f32) -> nova::AppWindow {
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.global::<nova::InterfaceStyle>().set_tv(tv);
    app.set_show_home(false);
    app.set_show_downloads(true);
    let offline = app.global::<nova::OfflineBridge>();
    offline.set_device_enabled(true);
    offline.set_rows(
        Rc::new(VecModel::from(
            [("one", "The Observatory", false), ("two", "Halt", true)]
                .map(
                    |(id, title, needs_source)| nova_ui_shared::SmartOfflineRow {
                        id: id.into(),
                        title: title.into(),
                        status: "Keep next 3 · 1 ready, 1 downloading".into(),
                        next: "S1 E3: starts when S1 E2 is done".into(),
                        enabled: true,
                        source_ready: !needs_source,
                        needs_source,
                        keep_count: 3,
                        ..Default::default()
                    },
                )
                .to_vec(),
        ))
        .into(),
    );
    offline.set_next_rows(
        Rc::new(VecModel::from(
            [
                (0, "one", "S1 E2", "12 MiB of 90 MiB", 1),
                (1, "one", "S1 E3", "Starts when S1 E2 is done", 0),
                (1, "two", "S1 E8", "Needs a source", 3),
            ]
            .map(
                |(group, policy, episode, detail, action)| nova_ui_shared::SmartNextRow {
                    group,
                    policy: policy.into(),
                    job: if group == 0 { "job".into() } else { "".into() },
                    title: if policy == "one" {
                        "The Observatory".into()
                    } else {
                        "Halt".into()
                    },
                    episode: episode.into(),
                    detail: detail.into(),
                    progress: 0.2,
                    action,
                    ..Default::default()
                },
            )
            .to_vec(),
        ))
        .into(),
    );
    offline.set_opened(true);
    app.window()
        .set_size(slint::LogicalSize::new(width, height));
    app.show().unwrap();
    settle(&app);
    app
}

#[test]
fn coming_next_offers_what_helps_and_shows_open_one_at_a_time() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::coming_next_offers_what_helps_and_shows_open_one_at_a_time"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    for width in [390., 1440.] {
        let app = open_with_shows(false, width, 1000.);
        let offline = app.global::<nova::OfflineBridge>();
        let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = picked.clone();
        offline.on_next_action(move |rule, job, action| {
            seen.borrow_mut()
                .push((rule.to_string(), job.to_string(), action))
        });
        for heading in ["Downloading now", "Next in line"] {
            // The Downloads page underneath has the same headings at its right.
            assert_eq!(
                ElementHandle::find_by_accessible_label(&app, heading)
                    .filter(|item| item.absolute_position().x < 1000.)
                    .count(),
                1,
                "{heading} once at {width}"
            );
        }
        assert!(!shows(&app, "Not out yet"));
        click(&app, "Pause");
        click(&app, "Choose");
        assert_eq!(
            &*picked.borrow(),
            &[
                ("one".into(), "job".into(), 1),
                ("two".into(), "".into(), 3)
            ]
        );
        click(&app, "Shows, 2 titles");
        assert!(!shows(&app, "Downloading now"));
        assert!(!shows(&app, "Keep next"), "options start closed");
        click(&app, "Options for Halt");
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "Include specials")
                .filter(|item| item.size().width < 100.)
                .count(),
            1,
            "only the opened show has its options at {width}"
        );
        click(&app, "Options for The Observatory");
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "Include specials")
                .filter(|item| item.size().width < 100.)
                .count(),
            1
        );
        click(&app, "This device");
        assert!(shows(&app, "Only while charging"));
        // Switched off, the first view says so and offers the switch.
        offline.set_device_enabled(false);
        click(&app, "Coming next, 3 titles");
        let turned = Rc::new(Cell::new(0));
        let seen = turned.clone();
        offline.on_device_toggle(move || seen.set(seen.get() + 1));
        click(&app, "Turn on");
        assert_eq!(turned.get(), 1);
    }
}

#[test]
fn a_remote_reaches_every_view_and_a_rule_opened_from_downloads() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::a_remote_reaches_every_view_and_a_rule_opened_from_downloads"
    )) {
        return;
    }
    use slint::platform::Key;
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = open_with_shows(true, 1280., 720.);
    let offline = app.global::<nova::OfflineBridge>();
    let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = picked.clone();
    offline
        .on_next_action(move |rule, _, action| seen.borrow_mut().push((rule.to_string(), action)));
    let actions = Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = actions.clone();
    offline.on_action(move |rule, action| seen.borrow_mut().push((rule.to_string(), action)));
    let budgets = Rc::new(Cell::new(0));
    let seen = budgets.clone();
    offline.on_budget(move |by| seen.set(seen.get() + by));
    // The views, then the list below them; a row without an action is quiet.
    key(&app, Key::DownArrow);
    key(&app, Key::Return);
    key(&app, Key::DownArrow);
    key(&app, Key::Return);
    key(&app, Key::DownArrow);
    key(&app, Key::Return);
    assert_eq!(&*picked.borrow(), &[("one".into(), 1), ("two".into(), 3)]);
    for _ in 0..3 {
        key(&app, Key::UpArrow);
    }
    key(&app, Key::RightArrow);
    key(&app, Key::DownArrow);
    key(&app, Key::DownArrow);
    key(&app, Key::RightArrow);
    key(&app, Key::Return);
    assert_eq!(&*actions.borrow(), &[("two".into(), 2)]);
    key(&app, Key::UpArrow);
    key(&app, Key::UpArrow);
    key(&app, Key::RightArrow);
    key(&app, Key::DownArrow);
    key(&app, Key::DownArrow);
    key(&app, Key::RightArrow);
    key(&app, Key::Return);
    assert_eq!(budgets.get(), 1);
    // A Downloads card's pill opens its rule.
    let weak = app.as_weak();
    offline.on_closed(move || {
        let app = weak.upgrade().unwrap();
        app.global::<nova::OfflineBridge>().set_opened(false);
    });
    key(&app, Key::Back);
    assert!(!offline.get_opened());
    offline.set_reveal_policy("two".into());
    offline.set_opened(true);
    settle(&app);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
    settle(&app);
    assert_eq!(offline.get_reveal_policy(), "");
    key(&app, Key::Return);
    assert_eq!(actions.borrow().last(), Some(&("two".into(), 0)));
}
