//! The device Downloads page dispatches stable IDs at phone and desktop widths.
use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition, Model, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

fn click(app: &nova::AppWindow, label: &str) {
    let element = ElementHandle::find_by_accessible_label(app, label)
        .next()
        .unwrap_or_else(|| {
            panic!(
                "missing Downloads control {label:?} at {:?}; downloads mounted: {}",
                app.window().size(),
                app.get_show_downloads()
            )
        });
    click_element(app, &element);
}

fn click_element(app: &nova::AppWindow, element: &ElementHandle) {
    let p = element.absolute_position();
    let size = element.size();
    assert!(size.height >= 40.0);
    let position = LogicalPosition::new(p.x + size.width / 2.0, p.y + size.height / 2.0);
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
}

// Back really leaves this root destination. Re-enter it before exercising
// another control; callbacks that record Home dispatch do not keep it mounted.
fn reopen_downloads(app: &nova::AppWindow) {
    app.invoke_navigate_section(5);
    let _ = ElementHandle::find_by_element_type_name(app, "DownloadsPage")
        .next()
        .expect("Downloads remounted after Back")
        .size();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
}

fn key(app: &nova::AppWindow, text: SharedString) {
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
}

#[test]
fn completed_episode_actions_keep_job_identity_across_layouts() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "completed_episode_actions_keep_job_identity_across_layouts"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.set_show_home(false);
    app.set_show_downloads(true);
    app.set_downloads_page_counts(Rc::new(VecModel::from(vec![1, 0, 1, 0])).into());
    app.set_downloads_page_groups(
        Rc::new(VecModel::from(vec![nova::DownloadGroup {
            id: "series-season-2".into(),
            title: "Downloaded series".into(),
            subtitle: "Season 2 · 1 · 42 MiB".into(),
            episodes: Rc::new(VecModel::from(vec![nova::DownloadEpisode {
                id: "download-stable-job".into(),
                title: "Real episode title".into(),
                badge: "S2 E3".into(),
                details: "42 MiB".into(),
                state: 1,
                progress: 0.42,
                action_label: "Resume".into(),
                action_kind: 4,
                ..Default::default()
            }]))
            .into(),
            ..Default::default()
        }]))
        .into(),
    );
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    app.on_downloads_page_action(move |id, kind| recorded.borrow_mut().push((id, kind)));
    let toggles = Rc::new(RefCell::new(Vec::new()));
    let recorded = toggles.clone();
    app.on_downloads_page_group_toggled(move |id| recorded.borrow_mut().push(id));
    let filters = Rc::new(RefCell::new(Vec::new()));
    let recorded = filters.clone();
    let weak = app.as_weak();
    app.on_downloads_page_filter_changed(move |filter| {
        recorded.borrow_mut().push(filter);
        weak.upgrade().unwrap().set_downloads_page_filter(filter);
    });
    let sorts = Rc::new(RefCell::new(Vec::new()));
    let recorded = sorts.clone();
    app.on_downloads_page_sort_changed(move |recent| recorded.borrow_mut().push(recent));
    let queries = Rc::new(RefCell::new(Vec::new()));
    let recorded = queries.clone();
    app.on_downloads_page_query_changed(move |query| recorded.borrow_mut().push(query));
    let backs = Rc::new(RefCell::new(0));
    let recorded = backs.clone();
    app.on_home_picked(move || *recorded.borrow_mut() += 1);
    for width in [390, 650, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        app.window().show().unwrap();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
        // Downloads is a phone-bar tab: opened directly it keeps the bar on
        // narrow layouts (the wide rail takes over from 700px).
        assert_eq!(
            ElementHandle::find_by_element_type_name(&app, "BottomNav").count(),
            usize::from(width < 700),
            "Downloads keeps the phone bar and retains its header Back control"
        );
        assert_eq!(
            ElementHandle::find_by_element_type_name(&app, "SideNav").count(),
            usize::from(width >= 700)
        );
        for component in ["DownloadSeriesCard", "DownloadEpisodeRow"] {
            for element in ElementHandle::find_by_element_type_name(&app, component) {
                let p = element.absolute_position();
                assert!(p.x >= 0.0);
                assert!(p.x + element.size().width <= width as f32 + 1.0);
            }
        }
        for (index, label) in [
            "All, 1 titles",
            "Unwatched, 0 titles",
            "In progress, 1 titles",
            "Watched, 0 titles",
        ]
        .into_iter()
        .enumerate()
        {
            // The horizontal rail reveals a selected chip, including filters
            // restored by the backend or carried across a phone rotation.
            app.set_downloads_page_filter(index as i32);
            // The compiled page bridge publishes selected changes on the UI
            // tick; wait for its reveal callback before measuring the pill.
            for _ in 0..2 {
                i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
            }
            let chip = ElementHandle::find_by_accessible_label(&app, label)
                .next()
                .unwrap();
            let p = chip.absolute_position();
            assert_eq!(chip.size().height, 44.0, "a full touch target");
            let rail = ElementHandle::find_by_element_id(&app, "DownloadsPage::filter_rail")
                .next()
                .unwrap();
            let rail_left = rail.absolute_position().x;
            assert!(
                p.x >= rail_left && p.x + chip.size().width <= rail_left + rail.size().width + 1.0,
                "{label} at width {width}: {p:?}, {:?}",
                chip.size()
            );
            click_element(&app, &chip);
        }
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "Back").count(),
            usize::from(width < 700),
            "sidebar destinations omit the header Back arrow"
        );
        key(&app, slint::platform::Key::LeftArrow.into());
        key(&app, slint::platform::Key::RightArrow.into());
        assert!(
            filters.borrow().ends_with(&[2, 3]),
            "the focused row steps with the arrows"
        );
        if width < 700 {
            let before_back = *backs.borrow();
            click(&app, "Back");
            assert_eq!(*backs.borrow(), before_back + 1, "header Back routes Home");
            assert!(!app.get_show_downloads());
            reopen_downloads(&app);
        }
        assert_eq!(
            filters.borrow().last(),
            Some(&3),
            "every visible filter must dispatch its index"
        );
        click(&app, "Newest first");
        let search = ElementHandle::find_by_element_type_name(&app, "SearchField")
            .next()
            .unwrap();
        click_element(&app, &search);
        key(&app, "x".into());
        assert_eq!(app.get_downloads_page_query().as_str(), "x");
        let before_back = *backs.borrow();
        key(&app, slint::platform::Key::Backspace.into());
        assert_eq!(app.get_downloads_page_query().as_str(), "");
        assert_eq!(
            *backs.borrow(),
            before_back,
            "text Backspace must not leave Downloads"
        );
        key(&app, slint::platform::Key::Escape.into());
        assert_eq!(
            *backs.borrow(),
            before_back + 1,
            "Escape from search routes Back"
        );
        assert!(!app.get_show_downloads());
        reopen_downloads(&app);
        click(&app, "Resume");
        // The timer updates episode models in place: the existing focused
        // Resume control must continue to activate after a progress update.
        let episodes = app
            .get_downloads_page_groups()
            .row_data(0)
            .unwrap()
            .episodes;
        let mut episode = episodes.row_data(0).unwrap();
        episode.progress = 0.6;
        episodes.set_row_data(0, episode);
        key(&app, slint::platform::Key::Return.into());
        key(&app, slint::platform::Key::Escape.into());
        assert_eq!(
            *backs.borrow(),
            before_back + 2,
            "Escape from control routes Back"
        );
        assert!(!app.get_show_downloads());
        reopen_downloads(&app);
        click(&app, "Delete downloaded file");
        click(&app, "Delete file");
        click(&app, "Collapse series");
        let groups = app.get_downloads_page_groups();
        let mut group = groups.row_data(0).unwrap();
        group.collapsed = true;
        groups.set_row_data(0, group.clone());
        let chevron = ElementHandle::find_by_element_type_name(&app, "IcChevronDown")
            .next()
            .unwrap();
        assert_eq!(
            chevron.size().width,
            24.0,
            "collapse control uses a vector icon"
        );
        group.collapsed = false;
        groups.set_row_data(0, group);
    }
    assert_eq!(
        filters.borrow().as_slice(),
        &[0, 1, 2, 3, 3, 0, 1, 2, 3, 3, 0, 1, 2, 3, 3]
    );
    assert_eq!(sorts.borrow().as_slice(), &[false, false, false]);
    assert!(!queries.borrow().is_empty());
    let expected_actions = (0..3)
        .flat_map(|_| {
            [
                (SharedString::from("download-stable-job"), 0),
                (SharedString::from("download-stable-job"), 0),
                (SharedString::from("download-stable-job"), 3),
            ]
        })
        .collect::<Vec<_>>();
    assert_eq!(actions.borrow().as_slice(), expected_actions.as_slice());
    assert_eq!(
        toggles.borrow().as_slice(),
        &[
            SharedString::from("series-season-2"),
            SharedString::from("series-season-2"),
            SharedString::from("series-season-2")
        ]
    );
    assert_eq!(*backs.borrow(), 8);
}

#[test]
fn group_toggles_update_rows_immediately_and_keep_header_fixed() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "group_toggles_update_rows_immediately_and_keep_header_fixed"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_show_home(false);
    app.set_show_downloads(true);
    let episodes = Rc::new(VecModel::from(vec![
        nova::DownloadEpisode {
            id: "episode".into(),
            title: "Episode".into(),
            action_label: "Play".into(),
            ..Default::default()
        };
        2
    ]));
    let groups = Rc::new(VecModel::from(vec![nova::DownloadGroup {
        id: "group".into(),
        title: "Series".into(),
        episodes: episodes.clone().into(),
        ..Default::default()
    }]));
    app.set_downloads_page_groups(groups.clone().into());
    let height = || {
        ElementHandle::find_by_element_type_name(&app, "DownloadSeriesCard")
            .next()
            .unwrap()
            .size()
            .height
    };
    let advance = |ms| {
        for _ in 0..ms {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
            let _ = height();
            let card = ElementHandle::find_by_element_type_name(&app, "DownloadSeriesCard")
                .next()
                .unwrap();
            let toggle = ElementHandle::find_by_accessible_label(
                &app,
                if groups.row_data(0).unwrap().collapsed {
                    "Expand series"
                } else {
                    "Collapse series"
                },
            )
            .next()
            .unwrap();
            let card_top = card.absolute_position().y;
            let toggle_top = toggle.absolute_position().y;
            assert!(
                toggle_top >= card_top && toggle_top + toggle.size().height <= card_top + 116.0,
                "chevron must stay inside the fixed header throughout expansion: card top={card_top}, toggle top={toggle_top}"
            );
        }
    };
    let collapse = |collapsed| {
        let mut group = groups.row_data(0).unwrap();
        group.collapsed = collapsed;
        groups.set_row_data(0, group);
    };
    app.show().unwrap();
    for (width, viewport_height) in [(390, 900), (820, 390), (1280, 900)] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, viewport_height));
        advance(300);
        let card_width = ElementHandle::find_by_element_type_name(&app, "DownloadSeriesCard")
            .next()
            .unwrap()
            .size()
            .width;
        let row_height = if card_width < 480.0 { 118.0 } else { 82.0 };
        let expanded_height = 116.0 + 2.0 * row_height;
        assert_eq!(height(), expanded_height);
        for (master, transitions) in [(true, true), (true, false), (false, true)] {
            app.global::<nova::Anim>().set_enabled(master);
            app.global::<nova::Anim>().set_transitions(transitions);
            let motion = master && transitions;
            collapse(true);
            advance(1);
            if motion {
                assert!(
                    height() > 116.0,
                    "the card eases shut while motion is enabled"
                );
                advance(400);
            }
            assert_eq!(
                height(),
                116.0,
                "the episode list closes (immediately when motion is off)"
            );
            assert_eq!(
                ElementHandle::find_by_element_type_name(&app, "DownloadEpisodeRow").count(),
                0,
                "collapsed cards retain no episode rows"
            );
            collapse(false);
            advance(1);
            if motion {
                assert!(
                    height() < expanded_height,
                    "the card eases open while motion is enabled"
                );
                advance(400);
            }
            assert_eq!(
                height(),
                expanded_height,
                "the episode list opens (immediately when motion is off)"
            );
            for row in ElementHandle::find_by_element_type_name(&app, "DownloadEpisodeRow") {
                assert_eq!(row.size().height, row_height);
            }
            advance(70);
            assert_eq!(
                height(),
                expanded_height,
                "chevron motion must not resize the list"
            );
        }
        // Periodic backend publication keeps row geometry stable.
        let mut row = episodes.row_data(0).unwrap();
        row.progress = 0.6;
        episodes.set_row_data(0, row);
        advance(1);
        assert_eq!(height(), expanded_height);
    }
}

#[test]
#[ignore = "requires a desktop display; SLINT_BACKEND=winit SLINT_RENDERER=femtovg"]
fn chevron_rotation_paints_intermediate_frames_inside_the_header() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "chevron_rotation_paints_intermediate_frames_inside_the_header"
    )) {
        return;
    }
    let app = nova::AppWindow::new().unwrap();
    nova_ui::initialize_fonts(app.window());
    app.set_show_home(false);
    app.set_show_downloads(true);
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    let groups = Rc::new(VecModel::from(vec![nova::DownloadGroup {
        id: "series".into(),
        title: "Downloaded series".into(),
        episodes: Rc::new(VecModel::from(vec![nova::DownloadEpisode {
            id: "episode".into(),
            title: "Episode".into(),
            action_label: "Play".into(),
            ..Default::default()
        }]))
        .into(),
        ..Default::default()
    }]));
    app.set_downloads_page_groups(groups.clone().into());
    app.show().unwrap();
    let weak = app.as_weak();
    let frames = Rc::new(RefCell::new(Vec::<Vec<bool>>::new()));
    let started = Rc::new(std::cell::Cell::new(None::<std::time::Instant>));
    let attempts = Rc::new(std::cell::Cell::new(0));
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(25),
        move || {
            let app = weak.upgrade().unwrap();
            if started.get().is_none() {
                attempts.set(attempts.get() + 1);
                assert!(attempts.get() < 40, "chevron fixture never painted");
                // The GPU canvas is created on the first presentation. Let
                // that and any page entrance finish before sampling rotation.
                if attempts.get() < 14 {
                    app.window().request_redraw();
                    return;
                }
            }
            let collapsed = groups.row_data(0).unwrap().collapsed;
            let toggle = ElementHandle::find_by_accessible_label(
                &app,
                if collapsed {
                    "Expand series"
                } else {
                    "Collapse series"
                },
            )
            .next()
            .unwrap();
            let p = toggle.absolute_position();
            let card = ElementHandle::find_by_element_type_name(&app, "DownloadSeriesCard")
                .next()
                .unwrap();
            assert!(
                p.y >= card.absolute_position().y
                    && p.y + toggle.size().height <= card.absolute_position().y + 116.0
            );
            let snapshot = app.window().take_snapshot().unwrap();
            let scale = app.window().scale_factor();
            // Crop the stationary button interior, excluding its border and title.
            // Comparing painted masks catches a snapping/non-rendered rotation,
            // which inspecting the animation property alone cannot establish.
            let x = ((p.x + 6.0) * scale).round() as u32;
            let y = ((p.y + 6.0) * scale).round() as u32;
            let side = (32.0 * scale).round() as u32;
            let mask = (y..y + side)
                .flat_map(|row| (x..x + side).map(move |col| (row, col)))
                .map(|(row, col)| {
                    let pixel = snapshot.as_slice()[(row * snapshot.width() + col) as usize];
                    pixel.r > 200 && pixel.g > 200 && pixel.b > 200
                })
                .collect::<Vec<_>>();
            if started.get().is_none() {
                if mask.iter().filter(|pixel| **pixel).count() < 8 {
                    return;
                }
                frames.borrow_mut().push(mask);
                started.set(Some(std::time::Instant::now()));
                let mut group = groups.row_data(0).unwrap();
                group.collapsed = true;
                groups.set_row_data(0, group);
            } else {
                frames.borrow_mut().push(mask);
                if started.get().unwrap().elapsed() >= std::time::Duration::from_millis(350) {
                    let frames = frames.borrow();
                    let first = frames.first().unwrap();
                    let last = frames.last().unwrap();
                    assert_ne!(first, last, "expanded and collapsed chevrons differ");
                    assert!(
                        frames.iter().any(|frame| frame != first && frame != last),
                        "GPU must paint intermediate chevron angles"
                    );
                    slint::quit_event_loop().unwrap();
                }
            }
            app.window().request_redraw();
        },
    );
    app.run().unwrap();
}

#[test]
fn long_download_actions_preserve_readable_episode_and_transfer_text() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::long_download_actions_preserve_readable_episode_and_transfer_text"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.set_show_home(false);
    app.set_show_downloads(true);
    app.window().show().unwrap();
    for (language, action) in [
        ("en", "Play downloaded file"),
        ("hr", "Reproducirajte preuzetu datoteku"),
    ] {
        slint::select_bundled_translation(language).unwrap();
        let episode = nova::DownloadEpisode {
            id: "job".into(),
            badge: "S12 E24".into(),
            title: "A long episode title with a meaningful beginning".into(),
            details: "1.8 GiB · 1080p · Waiting for the network connection".into(),
            action_label: action.into(),
            action_kind: 4,
            ..Default::default()
        };
        app.set_downloads_page_transfers(Rc::new(VecModel::from(vec![episode.clone()])).into());
        app.set_downloads_page_groups(
            Rc::new(VecModel::from(vec![nova::DownloadGroup {
                id: "series".into(),
                title: "Downloaded series".into(),
                episodes: Rc::new(VecModel::from(vec![episode])).into(),
                ..Default::default()
            }]))
            .into(),
        );
        for (width, height) in [
            (320, 1200),
            (360, 1200),
            (390, 1200),
            (800, 360),
            (1280, 900),
        ] {
            app.window()
                .set_size(slint::PhysicalSize::new(width, height));
            // The short landscape viewport must scroll past the retained
            // search/filter controls before an episode can be inspected.
            for delta_y in [10000.0, if height < 500 { -260.0 } else { 0.0 }] {
                app.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(width as f32 / 2.0, height as f32 - 30.0),
                        delta_x: 0.0,
                        delta_y,
                    });
                i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
            }
            for _ in 0..3 {
                for row in ElementHandle::find_by_element_type_name(&app, "DownloadEpisodeRow") {
                    let _ = row.size();
                }
                i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
            }
            let rows: Vec<_> =
                ElementHandle::find_by_element_type_name(&app, "DownloadEpisodeRow").collect();
            assert!(!rows.is_empty());
            for row in rows {
                let text = row
                    .query_descendants()
                    .match_id("DownloadEpisodeRow::episode_text")
                    .find_first()
                    .unwrap();
                let button = row
                    .query_descendants()
                    .match_id("DownloadEpisodeRow::episode_action")
                    .find_first()
                    .unwrap();
                // Cinema: a finished episode plays from one round icon action,
                // so the long label never takes row width. It stays the
                // button's accessible name in every language.
                assert_eq!(
                    (button.size().width, button.size().height),
                    (44.0, 44.0),
                    "{language} {width}: round play action"
                );
                assert_eq!(
                    button.accessible_label().as_deref(),
                    Some(action),
                    "{language} {width}: the localized action names the icon"
                );
                // With no label to make room for, compact rows no longer stack:
                // the title lane sits beside the badge, up to the action.
                assert_eq!(
                    row.size().height,
                    82.0,
                    "{language} {width}: icon rows keep one line of height"
                );
                assert!(
                    text.size().width >= 100.0,
                    "{language} {width}: metadata lane cramped: {:?}",
                    text.size()
                );
                assert!(
                    (text.absolute_position().x + text.size().width + 8.0
                        - button.absolute_position().x)
                        .abs()
                        < 0.5,
                    "{language} {width}: metadata lane ends 8px before the action"
                );
                assert!(
                    button.absolute_position().x + button.size().width
                        <= row.absolute_position().x + row.size().width - 51.5
                );
            }
        }
    }
    slint::select_bundled_translation("en").unwrap();
}

#[test]
fn offline_file_deletion_defaults_to_cancel_and_keeps_captured_identity() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::offline_file_deletion_defaults_to_cancel_and_keeps_captured_identity"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    app.on_downloads_page_action(move |id, action| {
        recorded.borrow_mut().push((id.to_string(), action))
    });
    let episodes = Rc::new(VecModel::from(vec![nova::DownloadEpisode {
        id: "original-job".into(),
        title: "Original downloaded episode".into(),
        action_kind: 4,
        action_label: "Play".into(),
        ..Default::default()
    }]));
    app.set_downloads_page_groups(
        Rc::new(VecModel::from(vec![nova::DownloadGroup {
            id: "group".into(),
            title: "Series".into(),
            episodes: episodes.clone().into(),
            ..Default::default()
        }]))
        .into(),
    );
    app.invoke_navigate_section(5);
    app.show().unwrap();
    for (width, height, tv) in [(390, 844, false), (1280, 900, false), (1280, 720, true)] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.global::<nova::InterfaceStyle>().set_tv(tv);
        episodes.set_row_data(
            0,
            nova::DownloadEpisode {
                id: "original-job".into(),
                title: "Original downloaded episode".into(),
                action_kind: 4,
                action_label: "Play".into(),
                ..Default::default()
            },
        );
        click(&app, "Delete downloaded file");
        assert_eq!(
            actions.borrow().len(),
            0,
            "opening confirmation must not delete a file"
        );
        key(&app, slint::platform::Key::Return.into());
        assert!(
            actions.borrow().is_empty(),
            "Cancel is the safe default on every input mode"
        );
        assert!(app.get_show_downloads());
        click(&app, "Delete downloaded file");
        key(&app, slint::platform::Key::Back.into());
        assert!(actions.borrow().is_empty());
        assert!(
            app.get_show_downloads(),
            "Back dismisses the confirmation first"
        );
        click(&app, "Delete downloaded file");
        // Replace the row while the confirmation is open, as a timer refresh,
        // completion or re-sort can do. Confirmation retains the original ID.
        episodes.set_row_data(
            0,
            nova::DownloadEpisode {
                id: "replacement-job".into(),
                title: "A different episode".into(),
                action_kind: 4,
                action_label: "Play".into(),
                ..Default::default()
            },
        );
        if tv {
            key(&app, slint::platform::Key::DownArrow.into());
            key(&app, slint::platform::Key::Return.into());
        } else {
            click(&app, "Delete file");
        }
        assert_eq!(
            actions.borrow().as_slice(),
            &[("original-job".to_string(), 3)]
        );
        actions.borrow_mut().clear();
    }
}

#[test]
fn failed_download_explanations_wrap_above_recovery_actions() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::failed_download_explanations_wrap_above_recovery_actions"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.set_downloads_page_transfers(Rc::new(VecModel::from(vec![nova::DownloadEpisode {
        id: "failed-job".into(), title: "Episode with a failed download".into(),
        details: "The server stopped responding while downloading this episode. Check your network connection, then retry the download or choose another stream with a working source. This full explanation must remain readable on every screen size.".into(),
        action_kind: 3, action_label: "Retry download".into(), ..Default::default()
    }])).into());
    app.invoke_navigate_section(5);
    app.show().unwrap();
    for (width, height, tv) in [
        (320, 1200, false),
        (800, 600, false),
        (1280, 900, false),
        (1280, 900, true),
    ] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.global::<nova::InterfaceStyle>().set_tv(tv);
        for _ in 0..4 {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
        }
        let row = ElementHandle::find_by_element_type_name(&app, "DownloadEpisodeRow")
            .next()
            .unwrap();
        let details = row
            .query_descendants()
            .match_id("DownloadEpisodeRow::failure_details")
            .find_first()
            .unwrap();
        let retry = row
            .query_descendants()
            .match_id("DownloadEpisodeRow::episode_action")
            .find_first()
            .unwrap();
        let recovery = ElementHandle::find_by_accessible_label(&app, "Choose another stream")
            .next()
            .unwrap();
        assert!(
            details.size().height > if tv { 24.0 } else { 18.0 },
            "explanation wraps instead of eliding at {width}"
        );
        assert!(details.size().width >= row.size().width - 17.0);
        assert!(details.absolute_position().y >= retry.absolute_position().y + retry.size().height);
        assert!(
            details.absolute_position().y + details.size().height <= recovery.absolute_position().y
        );
        assert!(
            recovery.absolute_position().y + recovery.size().height
                <= row.absolute_position().y + row.size().height
        );
    }
}

// Force geometry before advancing the deferred reveal tick, matching the
// embedded page's normal layout/event-loop publication sequence.
fn settle_download_geometry(app: &nova::AppWindow) {
    for _ in 0..4 {
        for component in [
            "DownloadDeleteDialog",
            "DownloadEpisodeRow",
            "DownloadButton",
        ] {
            for element in ElementHandle::find_by_element_type_name(app, component) {
                let _ = (element.absolute_position(), element.size());
            }
        }
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(10));
    }
}

fn assert_download_control_visible(app: &nova::AppWindow, label: &str) {
    let control = ElementHandle::find_by_accessible_label(app, label)
        .next()
        .unwrap();
    let top = control.absolute_position().y;
    assert!(
        top >= 0.0 && top + control.size().height <= app.window().size().height as f32,
        "{label} must be visible before activation: top={top}, size={:?}, viewport={:?}",
        control.size(),
        app.window().size()
    );
}

#[test]
fn delete_confirmation_reveals_selected_action_after_long_title_and_rotation() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::delete_confirmation_reveals_selected_action_after_long_title_and_rotation"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    app.on_downloads_page_action(move |id, action| {
        recorded.borrow_mut().push((id.to_string(), action))
    });
    app.set_downloads_page_groups(
        Rc::new(VecModel::from(vec![nova::DownloadGroup {
            id: "group".into(),
            title: "Series".into(),
            episodes: Rc::new(VecModel::from(vec![nova::DownloadEpisode {
                id: "long-title-job".into(),
                title: "A very long downloaded episode title with meaningful words "
                    .repeat(100)
                    .into(),
                action_kind: 4,
                action_label: "Play".into(),
                ..Default::default()
            }]))
            .into(),
            ..Default::default()
        }]))
        .into(),
    );
    app.invoke_navigate_section(5);
    app.show().unwrap();
    for (width, height, tv) in [(800, 320, false), (1280, 360, true)] {
        app.global::<nova::InterfaceStyle>().set_tv(false);
        app.window().set_size(slint::PhysicalSize::new(390, 844));
        settle_download_geometry(&app);
        click(&app, "Delete downloaded file");
        settle_download_geometry(&app);
        assert_download_control_visible(&app, "Cancel");
        app.global::<nova::InterfaceStyle>().set_tv(tv);
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        settle_download_geometry(&app);
        assert_download_control_visible(&app, "Cancel");
        key(&app, slint::platform::Key::Tab.into());
        settle_download_geometry(&app);
        assert_download_control_visible(&app, "Delete file");
        key(&app, slint::platform::Key::UpArrow.into());
        settle_download_geometry(&app);
        assert_download_control_visible(&app, "Cancel");
        key(&app, slint::platform::Key::Return.into());
        assert!(
            actions.borrow().is_empty(),
            "rotation and reveal retain the safe selection"
        );
    }
}

#[test]
fn tv_pages_through_long_failure_and_reveals_each_selected_action() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::tv_pages_through_long_failure_and_reveals_each_selected_action"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.global::<nova::InterfaceStyle>().set_tv(true);
    app.window().set_size(slint::PhysicalSize::new(1280, 720));
    app.set_downloads_page_transfers(Rc::new(VecModel::from(vec![nova::DownloadEpisode {
        id: "long-failure".into(), title: "Failed episode".into(),
        details: "The source failed while downloading. Check the connection and retry or choose another source. ".repeat(100).into(),
        action_kind: 3, action_label: "Retry download".into(), ..Default::default()
    }])).into());
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    app.on_downloads_page_action(move |id, action| {
        recorded.borrow_mut().push((id.to_string(), action))
    });
    app.invoke_navigate_section(5);
    app.show().unwrap();
    settle_download_geometry(&app);
    // Search -> filters -> sort -> failed transfer starts at the primary action.
    for _ in 0..3 {
        key(&app, slint::platform::Key::DownArrow.into());
        settle_download_geometry(&app);
    }
    assert_download_control_visible(&app, "Retry download");
    key(&app, slint::platform::Key::RightArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Cancel download");
    key(&app, slint::platform::Key::RightArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Choose another stream");
    key(&app, slint::platform::Key::LeftArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Cancel download");
    key(&app, slint::platform::Key::LeftArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Retry download");
    let details = || {
        ElementHandle::find_by_element_id(&app, "DownloadEpisodeRow::failure_details")
            .next()
            .unwrap()
    };
    let initial_top = details().absolute_position().y;
    assert!(
        details().size().height > 720.0,
        "fixture must exceed the viewport"
    );
    key(&app, slint::platform::Key::DownArrow.into());
    settle_download_geometry(&app);
    assert!(
        details().absolute_position().y < initial_top,
        "Down pages through the explanation before leaving the transfer"
    );
    let mut previous = details().absolute_position().y;
    for _ in 0..80 {
        if details().absolute_position().y + details().size().height <= 700.0 {
            break;
        }
        key(&app, slint::platform::Key::DownArrow.into());
        settle_download_geometry(&app);
        let current = details().absolute_position().y;
        assert!(current < previous, "each Down reveals more explanation");
        previous = current;
    }
    assert!(
        details().absolute_position().y + details().size().height <= 700.0,
        "the end of the full explanation is reachable"
    );
    key(&app, slint::platform::Key::RightArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Cancel download");
    key(&app, slint::platform::Key::RightArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Choose another stream");
    key(&app, slint::platform::Key::Return.into());
    assert_eq!(
        actions.borrow().as_slice(),
        &[("long-failure".to_string(), 2)]
    );
}

#[test]
fn tv_error_paging_request_belongs_to_one_job_across_row_changes() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::tv_error_paging_request_belongs_to_one_job_across_row_changes"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.global::<nova::InterfaceStyle>().set_tv(true);
    app.window().set_size(slint::PhysicalSize::new(1280, 720));
    app.set_downloads_page_transfers(Rc::new(VecModel::from((1..=3).map(|index| nova::DownloadEpisode {
        id: format!("failed-{index}").into(), title: format!("Failed episode {index}").into(),
        details: "The source failed while downloading. Check your connection and retry the download. ".repeat(60).into(),
        action_kind: 3, action_label: format!("Retry {index}").into(), ..Default::default()
    }).collect::<Vec<_>>())).into());
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    app.on_downloads_page_action(move |id, action| {
        recorded.borrow_mut().push((id.to_string(), action))
    });
    app.invoke_navigate_section(5);
    app.show().unwrap();
    settle_download_geometry(&app);
    // Query the heading/controls while they are visible. ElementHandle omits
    // offscreen layout elements after paging far into a failure explanation.
    let scroll = ElementHandle::find_by_element_id(&app, "DownloadsPage::groups-scroll")
        .next()
        .unwrap();
    let controls = ElementHandle::find_by_element_id(&app, "DownloadsPage::download_controls")
        .next()
        .unwrap();
    let readable_top = scroll.absolute_position().y + controls.size().height + 28.0;
    for _ in 0..3 {
        key(&app, slint::platform::Key::DownArrow.into());
        settle_download_geometry(&app);
    }
    let first_details_handle =
        ElementHandle::find_by_element_id(&app, "DownloadEpisodeRow::failure_details")
            .next()
            .unwrap();
    let first_details = || &first_details_handle;
    for _ in 0..80 {
        if first_details().absolute_position().y + first_details().size().height <= 700.0 {
            break;
        }
        key(&app, slint::platform::Key::DownArrow.into());
        settle_download_geometry(&app);
    }
    assert!(first_details().absolute_position().y + first_details().size().height <= 700.0);
    // Only the first delegate may consume this request. A newly focused
    // second/third failed row must not page or move again on the same key.
    key(&app, slint::platform::Key::DownArrow.into());
    settle_download_geometry(&app);
    assert_download_control_visible(&app, "Retry 2");
    key(&app, slint::platform::Key::Return.into());
    assert_eq!(actions.borrow().last(), Some(&("failed-2".to_string(), 0)));
    // Scope the handle to the delegate containing the stable Retry 2 action;
    // visibility-filtered global iteration no longer has stable row indexes.
    let second_row = ElementHandle::find_by_element_type_name(&app, "DownloadEpisodeRow")
        .find(|row| {
            row.query_descendants()
                .find_all()
                .iter()
                .any(|item| item.accessible_label().as_deref() == Some("Retry 2"))
        })
        .unwrap();
    let second_details_handle = second_row
        .query_descendants()
        .match_id("DownloadEpisodeRow::failure_details")
        .find_first()
        .unwrap();
    let second_details = || &second_details_handle;
    let before_page = second_details().absolute_position().y;
    key(&app, slint::platform::Key::DownArrow.into());
    settle_download_geometry(&app);
    assert!(
        second_details().absolute_position().y < before_page,
        "the next request pages only the second job"
    );
    // The primary row enters aligned to the bottom of the viewport. Its
    // explanation begins below that row, so the first Down can reveal more
    // text while its beginning still remains visible. Page until some text
    // actually lies above the readable lane before expecting Up to scroll.
    for _ in 0..10 {
        if second_details().absolute_position().y < readable_top - 1.0 {
            break;
        }
        key(&app, slint::platform::Key::DownArrow.into());
        settle_download_geometry(&app);
    }
    let scrolled_top = second_details().absolute_position().y;
    assert!(
        scrolled_top < readable_top - 1.0,
        "fixture has explanation text above the readable lane"
    );
    key(&app, slint::platform::Key::UpArrow.into());
    settle_download_geometry(&app);
    assert!(
        second_details().absolute_position().y > scrolled_top,
        "Up reveals the hidden beginning"
    );
    key(&app, slint::platform::Key::Return.into());
    assert_eq!(
        actions.borrow().last(),
        Some(&("failed-2".to_string(), 0)),
        "Up first pages toward the beginning of the same explanation"
    );
    key(&app, slint::platform::Key::UpArrow.into());
    settle_download_geometry(&app);
    key(&app, slint::platform::Key::Return.into());
    assert_eq!(
        actions.borrow().last(),
        Some(&("failed-1".to_string(), 2)),
        "reverse entry shows the previous explanation's tail/recovery action"
    );
    let tail_top = first_details().absolute_position().y;
    key(&app, slint::platform::Key::UpArrow.into());
    settle_download_geometry(&app);
    assert!(
        first_details().absolute_position().y > tail_top,
        "Up reviews the previous explanation from its tail instead of skipping it"
    );
    let mut previous = first_details().absolute_position().y;
    let mut reached_beginning = false;
    for _ in 0..80 {
        key(&app, slint::platform::Key::UpArrow.into());
        settle_download_geometry(&app);
        let current = first_details().absolute_position().y;
        if (current - previous).abs() < 0.5 {
            // After reaching the beginning, one more Up leaves the first row
            // for Sort. It must not jump back into another failed delegate.
            reached_beginning = true;
            break;
        }
        assert!(
            current > previous,
            "reverse paging moves steadily toward the beginning"
        );
        previous = current;
    }
    assert!(
        reached_beginning,
        "the full explanation is reviewable in reverse before leaving"
    );
}

#[test]
fn delete_watched_asks_with_the_size_and_only_then_deletes() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "delete_watched_asks_with_the_size_and_only_then_deletes"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    for (width, tv) in [(412, false), (1440, false), (1280, true)] {
        let app = nova::AppWindow::new().unwrap();
        app.global::<nova::Anim>().set_enabled(false);
        app.global::<nova::InterfaceStyle>().set_tv(tv);
        app.set_downloads_page_counts(Rc::new(VecModel::from(vec![2, 1, 0, 1])).into());
        app.set_downloads_page_groups(
            Rc::new(VecModel::from(vec![nova::DownloadGroup {
                id: "movie".into(),
                title: "Klaus".into(),
                collapsed: true,
                ..Default::default()
            }]))
            .into(),
        );
        let storage = app.global::<nova_ui_shared::DownloadsStorageBridge>();
        storage.set_any(true);
        storage.set_watched_note("Deleting these frees 1.9 GiB".into());
        let weak = app.as_weak();
        storage.on_ask_delete_watched(move || {
            let app = weak.upgrade().unwrap();
            let storage = app.global::<nova_ui_shared::DownloadsStorageBridge>();
            storage.set_question("Delete 1 watched download?".into());
            storage.set_question_detail("This frees 1.9 GiB on this device.".into());
        });
        let deleted = Rc::new(std::cell::Cell::new(0));
        let seen = deleted.clone();
        storage.on_delete_watched(move || seen.set(seen.get() + 1));
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        app.invoke_navigate_section(5);
        app.show().unwrap();
        settle_download_geometry(&app);
        let find = |label: &str| ElementHandle::find_by_accessible_label(&app, label).next();
        assert!(
            find("Delete watched").is_none(),
            "offered only while watched downloads are listed"
        );
        app.set_downloads_page_filter(3);
        settle_download_geometry(&app);
        let ask = || {
            if tv {
                key(&app, slint::platform::Key::Return.into());
            } else {
                click(&app, "Delete watched");
            }
            settle_download_geometry(&app);
        };
        if tv {
            // Search, filters, the Smart downloads row, then the action.
            for _ in 0..3 {
                key(&app, slint::platform::Key::DownArrow.into());
                settle_download_geometry(&app);
            }
        }
        ask();
        assert!(find("Delete 1 watched download?").is_some());
        assert!(find("This frees 1.9 GiB on this device.").is_some());
        // Return takes the safe choice.
        key(&app, slint::platform::Key::Return.into());
        settle_download_geometry(&app);
        assert!(find("Delete 1 watched download?").is_none());
        assert_eq!(deleted.get(), 0);
        ask();
        key(&app, slint::platform::Key::RightArrow.into());
        key(&app, slint::platform::Key::Return.into());
        settle_download_geometry(&app);
        assert_eq!(deleted.get(), 1, "at {width}, tv={tv}");
    }
}
