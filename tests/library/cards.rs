//! Responsive library cards show progress only for watched episodes.
use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, Model, VecModel};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn settle() {
    for _ in 0..10 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    }
}
fn elements(app: &nova::AppWindow, id: &str) -> Vec<ElementHandle> {
    // A card's poster, status, progress and caption live in its face component.
    ElementHandle::find_by_element_id(app, &format!("LibraryPage::{id}"))
        .chain(ElementHandle::find_by_element_id(
            app,
            &format!("LibraryCardFace::{id}"),
        ))
        .collect()
}
fn click(_app: &nova::AppWindow, item: ElementHandle) {
    item.mock_single_click(slint::platform::PointerEventButton::Left);
    settle();
}
fn open_card_menu(app: &nova::AppWindow, index: usize) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let card = elements(app, "library_card").remove(index);
    let p = card.absolute_position();
    let size = card.size();
    let position = slint::LogicalPosition::new(p.x + size.width / 2., p.y + size.height / 2.);
    app.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    // Admit the press through Flickable before its child's hold timer runs.
    for _ in 0..18 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    }
    app.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    settle();
}
fn search_button(app: &nova::AppWindow) -> ElementHandle {
    ElementHandle::find_by_element_type_name(app, "LibrarySearchButton")
        .next()
        .expect("search button")
}
fn label(app: &nova::AppWindow, text: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, text)
        .last()
        .expect(text)
}

/// One title or many, the first row starts at the same place.
#[test]
fn a_short_page_starts_where_a_long_one_does() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_short_page_starts_where_a_long_one_does"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_show_home(false);
    app.set_show_library(true);
    app.window().show().unwrap();
    for (width, height) in [(390, 844), (1440, 900)] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        let tops = [30, 3, 1].map(|count| {
            app.set_library(
                Rc::new(VecModel::from(
                    (0..count)
                        .map(|i| nova::MediaCard {
                            id: format!("s{i}").into(),
                            title: format!("Title {i}").into(),
                            ..Default::default()
                        })
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
            settle();
            elements(&app, "library_card")
                .iter()
                .map(|card| card.absolute_position().y)
                .fold(f32::INFINITY, f32::min)
        });
        assert!(tops[0].is_finite() && tops[0] > 0.0, "{tops:?}");
        assert!(
            tops.iter().all(|top| (top - tops[0]).abs() < 0.5),
            "{width}x{height}: {tops:?}"
        );
    }
}

#[test]
fn library_cards_fit_and_dispatch_progress_search_views_and_menus() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "library_cards_fit_and_dispatch_progress_search_views_and_menus"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_touch_menus(true);
    app.set_library(
        Rc::new(VecModel::from(
            [
                (0, 13, "Plan to Watch"),
                (5, 13, "Watching"),
                (13, 13, "Completed"),
                (0, 0, "Watching"),
            ]
            .into_iter()
            .enumerate()
            .map(
                |(i, (watched_count, episode_count, status))| nova::MediaCard {
                    id: format!("s{i}").into(),
                    title: "A long series title that must stay inside the card".into(),
                    year: "2026".into(),
                    media_type: "TV".into(),
                    status: status.into(),
                    status_key: status.into(),
                    badge: if i == 1 { "▶ Resume New Days" } else { "" }.into(),
                    watched_count,
                    episode_count,
                    watched: i == 2,
                    ..Default::default()
                },
            )
            .collect::<Vec<_>>(),
        ))
        .into(),
    );
    app.window().show().unwrap();
    for list in [false, true] {
        app.set_library_list_view(list);
        for width in [320, 390, 620, 1280] {
            app.window().set_size(slint::PhysicalSize::new(width, 2000));
            settle();
            let cards = elements(&app, "library_card");
            assert_eq!(cards.len(), 4);
            assert!(elements(&app, "library_card_menu").is_empty());
            if width < 700 {
                let bottom = elements(&app, "bottom").remove(0);
                assert!(bottom.computed_opacity() > 0.99);
                assert!((bottom.absolute_position().y + bottom.size().height - 2000.0).abs() < 0.5);
            }
            assert_eq!(elements(&app, "library_progress").len(), 2);
            assert_eq!(elements(&app, "library_progress_track").len(), 2);
            for ((track, fill), fraction) in elements(&app, "library_progress_track")
                .into_iter()
                .zip(elements(&app, "library_progress_fill"))
                .zip([5.0 / 13.0, 1.0])
            {
                assert!((fill.absolute_position().x - track.absolute_position().x).abs() < 0.5);
                assert!((fill.absolute_position().y - track.absolute_position().y).abs() < 0.5);
                assert!((fill.size().width - track.size().width * fraction).abs() < 0.5);
            }
            for (track, count) in elements(&app, "library_progress_track")
                .into_iter()
                .zip(elements(&app, "library_episode_count"))
            {
                let rail_center = track.absolute_position().y + track.size().height / 2.0;
                let count_center = count.absolute_position().y + count.size().height / 2.0;
                assert!(
                    (rail_center - count_center).abs() < 0.5,
                    "progress rail and count must align at {width}px, list={list}"
                );
            }
            let counts: Vec<_> = elements(&app, "library_episode_count")
                .iter()
                .filter_map(|e| e.accessible_label())
                .collect();
            assert_eq!(counts, ["5 / 13", "13 / 13"]);
            for name in [
                "library_title",
                "library_metadata",
                "library_episode_count",
                "library_caption",
            ] {
                for child in elements(&app, name) {
                    let p = child.absolute_position();
                    let s = child.size();
                    assert!(
                        cards.iter().any(|c| {
                            let cp = c.absolute_position();
                            let cs = c.size();
                            p.x >= cp.x - 0.5
                                && p.y >= cp.y - 0.5
                                && p.x + s.width <= cp.x + cs.width + 0.5
                                && p.y + s.height <= cp.y + cs.height + 0.5
                        }),
                        "{name} must fit at {width}px, list={list}"
                    );
                }
            }
        }
    }
    // The view controls are real, and opening a card still uses its model index.
    app.window().set_size(slint::PhysicalSize::new(390, 1000));
    settle();
    click(&app, label(&app, "Grid view"));
    assert!(!app.get_library_list_view());
    click(&app, label(&app, "List view"));
    assert!(app.get_library_list_view());
    let opened = Rc::new(RefCell::new(Vec::new()));
    let record = opened.clone();
    app.on_library_item_picked(move |i| record.borrow_mut().push(i));
    click(&app, elements(&app, "library_title").remove(1));
    assert_eq!(*opened.borrow(), [1]);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let record = actions.clone();
    app.on_library_watch_action(move |i, a| record.borrow_mut().push((i, a)));
    open_card_menu(&app, 1);
    click(&app, label(&app, "Mark watched"));
    assert_eq!(*actions.borrow(), [(1, 1)]);
    assert_eq!(
        *opened.borrow(),
        [1],
        "holding a card must not open the title"
    );
    let statuses = Rc::new(RefCell::new(Vec::new()));
    let record = statuses.clone();
    app.on_library_status_action(move |i, a| record.borrow_mut().push((i, a)));
    open_card_menu(&app, 1);
    click(&app, label(&app, "Change status"));
    click(&app, label(&app, "Plan to Watch"));
    assert_eq!(*statuses.borrow(), [(1, 5)]);
    for (label_text, code) in [
        ("Watching", 6),
        ("Completed", 7),
        ("New episodes", 8),
        ("On hold", 1),
        ("Dropped", 2),
        ("Automatic", 0),
    ] {
        open_card_menu(&app, 1);
        click(&app, label(&app, "Change status"));
        click(&app, label(&app, label_text));
        assert_eq!(statuses.borrow().last(), Some(&(1, code)));
    }

    assert_eq!(*opened.borrow(), [1]);
    click(&app, label(&app, "Search library"));
    assert!(app.get_library_search_open());
    app.set_library_query("test".into());
    let changes = Rc::new(RefCell::new(0));
    let record = changes.clone();
    app.on_library_view_changed(move || *record.borrow_mut() += 1);
    click(&app, search_button(&app));
    assert!(!app.get_library_search_open());
    assert!(app.get_library_query().is_empty());
    assert_eq!(*changes.borrow(), 1);

    // Sorting and text edits must reach the backend refresh callback.
    click(&app, elements(&app, "library_sort").remove(0));
    click(&app, label(&app, "Title"));
    assert_eq!(app.get_library_sort(), 1);
    assert_eq!(*changes.borrow(), 2);
    click(&app, search_button(&app));
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: "f".into() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: "f".into() });
    settle();
    assert_eq!(app.get_library_query(), "f");
    assert_eq!(*changes.borrow(), 3);
    // Android Back closes the search before leaving the library.
    app.set_system_back_request(app.get_system_back_request() + 1);
    settle();
    assert!(!app.get_library_search_open());
    assert!(app.get_library_query().is_empty());
    assert_eq!(*changes.borrow(), 4);

    open_card_menu(&app, 1);
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Mark watched")
            .next()
            .is_some()
    );
    // A filtered/sorted refresh may reuse the slot for a different identity.
    // The pending sheet must close instead of applying its action to that row.
    let model = app.get_library();
    let replacement = vec![model.row_data(1).unwrap(), model.row_data(0).unwrap()];
    app.set_library(Rc::new(VecModel::from(replacement)).into());
    settle();
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Mark watched")
            .next()
            .is_none()
    );
    assert_eq!(*actions.borrow(), [(1, 1)]);
}

#[test]
fn tv_library_keeps_standard_columns_and_remote_context_actions() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "tv_library_keeps_standard_columns_and_remote_context_actions"
    )) {
        return;
    }
    use slint::platform::{Key, WindowEvent};
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_library_min_cols(8);
    app.set_library(
        Rc::new(VecModel::from(
            (0..20)
                .map(|i| nova::MediaCard {
                    id: format!("tv-{i}").into(),
                    title: format!("TV title {i}").into(),
                    media_type: "TV".into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    app.window().set_size(slint::PhysicalSize::new(1280, 720));
    app.window().show().unwrap();
    settle();
    let standard_width = elements(&app, "library_card")[0].size().width;
    app.global::<nova::InterfaceStyle>().set_tv(true);
    settle();
    assert_eq!(app.get_library_min_cols(), 8);
    assert!(elements(&app, "library_card")[0].size().width > standard_width * 1.5);

    let opened = Rc::new(RefCell::new(Vec::new()));
    let record = opened.clone();
    app.on_library_item_picked(move |i| record.borrow_mut().push(i));
    app.set_library_kb_zone(2);
    app.set_library_kb_idx(0);
    app.set_kb_active(true);
    app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert!(opened.borrow().is_empty(), "OK must wait for release");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(700));
    settle();
    app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    assert!(
        opened.borrow().is_empty(),
        "held OK must only open the context menu"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Mark watched")
            .next()
            .is_some()
    );
    app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Escape.into(),
    });
    settle();

    // A normal OK remains one primary action. Menu can reopen actions without
    // a mouse or a touch-enabled platform flag.
    app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    settle();
    assert_eq!(*opened.borrow(), [0]);
    // Desktop TV still accepts the mouse, and a direction resumes remote
    // navigation from the title selected with the pointer.
    click(&app, elements(&app, "library_title").remove(1));
    assert_eq!(*opened.borrow(), [0, 1]);
    assert!(!app.get_kb_active());
    app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::LeftArrow.into(),
    });
    app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::LeftArrow.into(),
    });
    settle();
    assert!(app.get_kb_active());
    assert_eq!(app.get_library_kb_idx(), 0);
    app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Menu.into(),
    });
    app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Menu.into(),
    });
    settle();
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Mark watched")
            .next()
            .is_some()
    );
    app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Escape.into(),
    });
    settle();

    // Remote navigation reveals a later row instead of leaving focus offscreen.
    app.set_library_kb_idx(16);
    settle();
    assert!(app.get_library_scroll_y() < 0.0);
    assert!(
        !app.get_library_search_open(),
        "entering TV mode must not open an editor"
    );
    app.global::<nova::InterfaceStyle>().set_tv(false);
    settle();
    assert_eq!(app.get_library_min_cols(), 8);
    assert!((elements(&app, "library_card")[0].size().width - standard_width).abs() < 1.0);
}

#[test]
fn desktop_keyboard_reaches_library_toolbar_and_search_without_entry_autofocus() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::desktop_keyboard_reaches_library_toolbar_and_search_without_entry_autofocus"
    )) {
        return;
    }
    use slint::platform::{Key, WindowEvent};
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_library_category_names(Rc::new(VecModel::from(vec!["Watching".into()])).into());
    app.set_library(
        Rc::new(VecModel::from(vec![nova::MediaCard {
            id: "keyboard-title".into(),
            title: "Keyboard title".into(),
            ..Default::default()
        }]))
        .into(),
    );
    let changes = Rc::new(RefCell::new(0));
    let record = changes.clone();
    app.on_library_view_changed(move || *record.borrow_mut() += 1);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let record = opened.clone();
    app.on_library_item_picked(move |index| record.borrow_mut().push(index));
    let key = |text: slint::SharedString| {
        app.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    };
    app.window().show().unwrap();
    for width in [390, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        app.set_library_kb_zone(0);
        settle();
        key("x".into());
        assert!(!app.get_library_search_open());
        assert!(app.get_library_query().is_empty());

        // The existing arrow route includes the toolbar between filters/cards.
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 1);
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 3);
        for _ in 0..5 {
            key(Key::LeftArrow.into());
        }
        app.set_library_sort(0);
        let before = *changes.borrow();
        // Return opens the sort menu; Return again picks its first sort.
        key(Key::Return.into());
        assert_eq!(
            *changes.borrow(),
            before,
            "opening the menu changes nothing"
        );
        key(Key::Return.into());
        assert_eq!(app.get_library_sort(), 3);
        assert_eq!(*changes.borrow(), before + 1, "sort refreshes its view");
        // Past Filters and Pick for me to the view switch.
        for _ in 0..3 {
            key(Key::RightArrow.into());
        }
        key(Key::Return.into());
        assert!(!app.get_library_list_view());
        key(Key::RightArrow.into());
        key(Key::Return.into());
        assert!(app.get_library_list_view());
        key(Key::RightArrow.into());
        key(Key::Return.into());
        assert!(app.get_library_search_open());
        key("needle".into());
        assert_eq!(app.get_library_query(), "needle");
        key(Key::Escape.into());
        assert!(!app.get_library_search_open());
        assert!(app.get_library_query().is_empty());
        assert_eq!(app.get_library_kb_zone(), 3);

        // Tab and Shift+Tab share toolbar state, with no pointer/editor needed.
        app.set_library_kb_zone(0);
        key(Key::Tab.into()); // sort
        key(Key::Tab.into()); // filters
        key(Key::Tab.into()); // pick for me
        key(Key::Tab.into()); // grid
        key(Key::Tab.into()); // list
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        });
        key(Key::Tab.into()); // back to grid
        app.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        });
        key(Key::Return.into());
        assert!(!app.get_library_list_view(), "Shift+Tab returns to grid");
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 2);
        key(Key::Return.into());

        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        key("f".into());
        app.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        assert!(app.get_library_search_open(), "Ctrl+F opens Library search");
        assert_eq!(app.get_library_kb_zone(), 3);
        key("retained".into());
        assert_eq!(app.get_library_query(), "retained");
        key(Key::Tab.into());
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 2);
        key(Key::Return.into());

        // Returning to Library preserves its card and query, without typing
        // into the editor until search is explicitly activated again.
        app.set_modal_visible(true);
        settle();
        app.set_modal_visible(false);
        settle();
        assert_eq!(app.get_library_kb_zone(), 2);
        key("x".into());
        assert_eq!(app.get_library_query(), "retained");
        key(Key::Escape.into());
        assert!(!app.get_library_search_open());
    }
    assert_eq!(*opened.borrow(), [0, 0, 0, 0]);

    // With no filters or results the toolbar remains reachable and usable.
    app.set_library_category_names(Default::default());
    app.set_library(Default::default());
    app.set_library_kb_zone(0);
    key(Key::DownArrow.into());
    assert_eq!(app.get_library_kb_zone(), 3);
    for _ in 0..5 {
        key(Key::RightArrow.into());
    }
    key(Key::Return.into());
    assert!(app.get_library_search_open());
}

#[test]
fn library_search_shortcut_works_while_smart_collections_owns_focus() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::library_search_shortcut_works_while_smart_collections_owns_focus"
    )) {
        return;
    }
    use slint::platform::{Key, WindowEvent};
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_library(
        Rc::new(VecModel::from(vec![nova::MediaCard {
            id: "keyboard-title".into(),
            title: "Keyboard title".into(),
            ..Default::default()
        }]))
        .into(),
    );
    let smart = app.global::<nova::SmartCollectionsBridge>();
    smart.set_rows(
        Rc::new(VecModel::from(vec![nova::SmartCollectionRow {
            id: "weekend".into(),
            name: "Weekend".into(),
        }]))
        .into(),
    );
    smart.on_selected(|_| panic!("page keyboard shortcuts must not pick a smart collection"));
    let key = |text: slint::SharedString| {
        app.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    };
    app.window().show().unwrap();
    for width in [390, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        app.set_library_kb_zone(0);
        settle();
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 4);
        // Tab leaves the rail's native scope for Library's Sort control.
        key(Key::Tab.into());
        assert_eq!(app.get_library_kb_zone(), 3);
        key("x".into());
        assert!(!app.get_library_search_open());
        assert!(app.get_library_query().is_empty());
        // Return opens the sort menu: Last watched, Recently added, Title,
        // Release year, then the two directions.
        app.set_library_sort(0);
        key(Key::Return.into());
        assert!(
            ElementHandle::find_by_element_type_name(&app, "LibrarySortMenu")
                .next()
                .is_some()
        );
        key(Key::DownArrow.into());
        key(Key::DownArrow.into());
        key(Key::Return.into());
        assert_eq!(app.get_library_sort(), 1);
        assert!(
            ElementHandle::find_by_element_type_name(&app, "LibrarySortMenu")
                .next()
                .is_none()
        );
        // Title's natural order is A→Z, so Descending reverses it.
        key(Key::Return.into());
        for _ in 0..4 {
            key(Key::DownArrow.into());
        }
        key(Key::Return.into());
        assert!(app.get_library_sort_reversed());
        key(Key::Return.into());
        for _ in 0..5 {
            key(Key::DownArrow.into());
        }
        key(Key::Return.into());
        assert!(!app.get_library_sort_reversed());
        key(Key::UpArrow.into());
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 4);

        // Shift+Tab targets the Search button, without opening its editor.
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        });
        key(Key::Tab.into());
        app.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        });
        assert_eq!(app.get_library_kb_zone(), 3);
        key("x".into());
        assert!(!app.get_library_search_open());
        assert!(app.get_library_query().is_empty());
        key(Key::Return.into());
        assert!(app.get_library_search_open());
        key(Key::Escape.into());
        key(Key::UpArrow.into());
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 4);

        // An arrow is handled by the rail itself, ensuring this exercises its
        // separate FocusScope instead of only setting Library's zone value.
        key(Key::RightArrow.into());
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        key("f".into());
        app.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        assert!(app.get_library_search_open());
        assert_eq!(app.get_library_kb_zone(), 3);
        assert!(app.get_library_query().is_empty());
        key("retained".into());
        assert_eq!(app.get_library_query(), "retained");
        key(Key::Tab.into());
        key(Key::DownArrow.into());
        assert_eq!(app.get_library_kb_zone(), 2);
        app.set_modal_visible(true);
        settle();
        app.set_modal_visible(false);
        settle();
        assert_eq!(app.get_library_kb_zone(), 2);
        key("x".into());
        assert_eq!(app.get_library_query(), "retained");
        key(Key::UpArrow.into()); // toolbar
        key(Key::UpArrow.into()); // page navigation
        key(Key::DownArrow.into()); // smart collections
        assert_eq!(app.get_library_kb_zone(), 4);
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        key("f".into());
        app.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        assert!(
            app.get_library_search_open(),
            "Ctrl+F keeps existing search open"
        );
        assert_eq!(app.get_library_query(), "retained");
        key(Key::Escape.into());
        assert!(!app.get_library_search_open());
        assert!(app.get_library_query().is_empty());
    }
}
