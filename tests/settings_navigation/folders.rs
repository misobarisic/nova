//! Settings → Your folders: list, actions of a folder, and the page to choose
//! a title, by pointer, by keyboard and at the smallest width.
#![cfg(not(feature = "live-preview"))]
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use nova::{LocalChoiceRow, LocalFolderRow, LocalFoldersBridge, LocalResultRow};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, VecModel};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn settle() {
    for _ in 0..40 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
        slint::platform::update_timers_and_animations();
    }
}

fn press(app: &nova::AppWindow, key: Key) {
    for event in [
        WindowEvent::KeyPressed { text: key.into() },
        WindowEvent::KeyReleased { text: key.into() },
    ] {
        app.window().dispatch_event(event);
    }
    settle();
}

fn button(app: &nova::AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
}

fn folder(id: &str, name: &str, status: &str) -> LocalFolderRow {
    LocalFolderRow {
        id: id.into(),
        name: name.into(),
        place: format!("/media/{name}").into(),
        status: status.into(),
        ..Default::default()
    }
}

fn open(width: u32) -> (nova::AppWindow, Rc<RefCell<Vec<String>>>) {
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.on_settings_search_matches(|query, haystack| {
        nova_ui::settings_search_matches(&query, &haystack)
    });
    app.window().set_size(slint::PhysicalSize::new(width, 900));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let page = app.global::<LocalFoldersBridge>();
    page.set_offered(true);
    page.set_folders(
        Rc::new(VecModel::from(vec![
            LocalFolderRow {
                new_titles: 2,
                ..folder("a", "Series", "214 videos, 188 matched.")
            },
            LocalFolderRow {
                scanning: true,
                ..folder("b", "Movies", "Scanning. 86 videos found so far.")
            },
        ]))
        .into(),
    );
    page.set_choices(
        Rc::new(VecModel::from(vec![LocalChoiceRow {
            id: "a:office".into(),
            name: "The Office".into(),
            note: "22 videos. 2 series have this name.".into(),
        }]))
        .into(),
    );
    macro_rules! note {
        ($set:ident, $text:literal) => {{
            let calls = calls.clone();
            page.$set(move || calls.borrow_mut().push($text.into()));
        }};
        ($set:ident, $text:literal, id) => {{
            let calls = calls.clone();
            page.$set(move |id| calls.borrow_mut().push(format!("{} {id}", $text)));
        }};
    }
    note!(on_open_file, "open file");
    note!(on_add_folder, "add folder");
    note!(on_stop_scan, "stop");
    note!(on_use_title, "use");
    note!(on_ignore_files, "ignore");
    note!(on_scan_folder, "scan", id);
    note!(on_allow_folder, "allow", id);
    note!(on_add_to_library, "library", id);
    note!(on_remove_folder, "remove", id);
    note!(on_pick, "pick", id);
    let weak = app.as_weak();
    page.on_toggle_actions(move |id| {
        let app = weak.unwrap();
        let page = app.global::<LocalFoldersBridge>();
        let at = page.get_folders().iter().position(|row| row.id == id);
        page.set_actions_index(at.map_or(-1, |at| at as i32));
        page.set_actions_count(3);
        page.set_remove_armed(false);
    });
    let weak = app.as_weak();
    page.on_open_match(move |_| {
        let app = weak.unwrap();
        let page = app.global::<LocalFoldersBridge>();
        page.set_match_label("22 videos in The Office / Season 2".into());
        page.set_results(
            Rc::new(VecModel::from(vec![
                LocalResultRow {
                    title: "The Office".into(),
                    note: "Series, 2005".into(),
                    fit: "All 22 videos fit".into(),
                    ..Default::default()
                },
                LocalResultRow {
                    title: "The Office".into(),
                    note: "Series, 2001".into(),
                    fit: "6 of 22 videos fit".into(),
                    ..Default::default()
                },
            ]))
            .into(),
        );
        page.set_folder_offered(true);
        page.set_can_use(true);
        page.set_kb(0);
        page.set_match_open(true);
    });
    let weak = app.as_weak();
    page.on_close_match(move || {
        let app = weak.unwrap();
        app.global::<LocalFoldersBridge>().set_match_open(false);
    });
    app.window().show().unwrap();
    app.set_show_home(false);
    app.set_show_settings(true);
    settle();
    app.set_settings_selected_id(21);
    app.invoke_more_bridge_settings_section_picked(21);
    settle();
    (app, calls)
}

#[test]
fn folder_actions_and_the_title_page_work_with_a_pointer() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "folder_actions_and_the_title_page_work_with_a_pointer"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    for width in [412, 1440] {
        let (app, calls) = open(width);
        let page = app.global::<LocalFoldersBridge>();
        let tap = |label: &str| {
            button(&app, label)
                .unwrap_or_else(|| panic!("no {label} at {width}"))
                .invoke_accessible_default_action();
            settle();
        };
        tap("Open file");
        tap("Stop");
        tap("More actions for Series");
        tap("Scan now");
        tap("Add 2 matched titles to My Library");
        tap("Remove from Nova");
        assert!(page.get_remove_armed());
        tap("Press again to remove");
        tap("Add folder");
        assert_eq!(
            *calls.borrow(),
            [
                "open file",
                "stop",
                "scan a",
                "library a",
                "remove a",
                "add folder"
            ],
            "at {width}"
        );
        calls.borrow_mut().clear();

        for button in ElementHandle::find_by_element_type_name(&app, "PillButton") {
            let (at, size) = (button.absolute_position(), button.size());
            assert!(size.height >= 44.0, "target of {} at {width}", size.height);
            assert!(at.x >= 0.0 && at.x + size.width <= width as f32 + 0.5);
        }

        page.invoke_open_match("a:office".into());
        settle();
        assert!(button(&app, "Open file").is_none());
        let results: Vec<_> = ElementHandle::find_by_accessible_label(&app, "The Office")
            .filter(|e| e.accessible_role() == Some(AccessibleRole::RadioButton))
            .collect();
        assert_eq!(results.len(), 2);
        results[1].invoke_accessible_default_action();
        settle();
        tap("Use this title");
        tap("Ignore these videos");
        assert_eq!(*calls.borrow(), ["pick 1", "use", "ignore"]);
        // Back belongs to the title page first.
        press(&app, Key::Back);
        assert!(!page.get_match_open());
        assert!(button(&app, "Open file").is_some());
    }
}

/// Android can take the right to read a folder back.
#[test]
fn a_folder_that_may_not_be_read_offers_to_allow_it_again() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_folder_that_may_not_be_read_offers_to_allow_it_again"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, calls) = open(412);
    let page = app.global::<LocalFoldersBridge>();
    let hint = |app: &nova::AppWindow| {
        ElementHandle::find_by_element_type_name(app, "SettingsGroupNote").count()
    };
    let notes = hint(&app);
    page.set_on_android(true);
    page.get_folders().set_row_data(
        0,
        LocalFolderRow {
            warning: true,
            denied: true,
            ..folder("a", "Series", "Nova is not allowed to read this folder.")
        },
    );
    settle();
    assert_eq!(hint(&app), notes + 1, "which folders Android refuses");
    page.invoke_toggle_actions("a".into());
    settle();
    assert!(button(&app, "Scan now").is_none());
    button(&app, "Allow again")
        .unwrap()
        .invoke_accessible_default_action();
    settle();
    assert_eq!(*calls.borrow(), ["allow a"]);
}

#[test]
fn videos_on_this_device_are_a_switch_only_on_android() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "videos_on_this_device_are_a_switch_only_on_android"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, calls) = open(1440);
    let page = app.global::<LocalFoldersBridge>();
    let switch = |app: &nova::AppWindow| {
        ElementHandle::find_by_accessible_label(app, "Videos on this device")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Checkbox))
    };
    assert!(switch(&app).is_none());
    let choice = page.invoke_choice_row(0);
    page.set_on_android(true);
    settle();
    assert_eq!(page.invoke_choice_row(0), choice + 1);
    let checked = || switch(&app).unwrap().accessible_checked();
    let click = |x: f32| {
        let at = switch(&app).unwrap();
        let (corner, size) = (at.absolute_position(), at.size());
        let position = slint::LogicalPosition::new(corner.x + x, corner.y + size.height / 2.0);
        let button = slint::platform::PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            app.window().dispatch_event(event);
        }
        settle();
    };
    // On the switch, on the text of its row, and with a remote.
    let ways: [&dyn Fn(); 3] = [&|| click(20.0), &|| click(-120.0), &|| {
        page.set_kb(page.invoke_device_row());
        press(&app, Key::Return);
    }];
    for way in ways {
        let answers = calls.clone();
        let weak = app.as_weak();
        page.on_show_device_videos(move |on| {
            answers.borrow_mut().push(format!("device {on}"));
            // Android refused.
            let app = weak.unwrap();
            app.global::<LocalFoldersBridge>().set_device_videos(false);
        });
        calls.borrow_mut().clear();
        for _ in 0..2 {
            way();
            assert_eq!(checked(), Some(false), "a refusal sets it back");
        }
        assert_eq!(*calls.borrow(), ["device true", "device true"]);
        page.on_show_device_videos(|_| {});
        way();
        assert_eq!(checked(), Some(true));
        way();
        assert_eq!(checked(), Some(false));
    }
}

#[test]
fn every_row_can_be_reached_with_a_remote() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "every_row_can_be_reached_with_a_remote"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let (app, calls) = open(1440);
    let page = app.global::<LocalFoldersBridge>();
    // Into the page from its header.
    for _ in 0..3 {
        if page.get_kb() == 0 && !calls.borrow().is_empty() {
            break;
        }
        press(&app, Key::DownArrow);
    }
    page.set_kb(0);
    calls.borrow_mut().clear();
    press(&app, Key::Return);
    assert_eq!(*calls.borrow(), ["open file"]);
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    assert_eq!(page.get_actions_index(), 0);
    for _ in 0..3 {
        press(&app, Key::DownArrow);
        press(&app, Key::Return);
    }
    assert!(page.get_remove_armed());
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    assert_eq!(
        *calls.borrow(),
        ["open file", "scan a", "library a", "stop", "add folder"]
    );
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    assert!(page.get_match_open());
    calls.borrow_mut().clear();
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    press(&app, Key::DownArrow);
    press(&app, Key::DownArrow);
    let whole = page.get_whole_folder();
    press(&app, Key::Return);
    assert_ne!(page.get_whole_folder(), whole);
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    press(&app, Key::DownArrow);
    press(&app, Key::Return);
    assert_eq!(*calls.borrow(), ["pick 0", "use", "ignore"]);
}

#[test]
fn page_is_absent_where_folders_are_not_offered() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "page_is_absent_where_folders_are_not_offered"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(1440, 900));
    app.window().show().unwrap();
    app.set_show_home(false);
    app.set_show_settings(true);
    settle();
    assert!(
        crate::destinations::find(&app, "settings:addons")
            .next()
            .is_some()
    );
    assert!(
        crate::destinations::find(&app, "settings:folders")
            .next()
            .is_none()
    );
    app.global::<LocalFoldersBridge>().set_offered(true);
    settle();
    assert!(
        crate::destinations::find(&app, "settings:folders")
            .next()
            .is_some()
    );
}
