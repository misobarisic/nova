//! Library search uses the same expandable/fading transition as episode search.
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::ComponentHandle;
use std::time::Duration;

fn tick(app: &nova::AppWindow, ms: u64) {
    for _ in 0..ms.div_ceil(10) {
        for e in ElementQuery::from_root(app)
            .match_predicate(|_| true)
            .find_all()
        {
            let _ = (e.size(), e.absolute_position(), e.computed_opacity());
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(10));
    }
}
fn element(app: &nova::AppWindow, name: &str) -> ElementHandle {
    ElementHandle::find_by_element_id(app, &format!("LibraryPage::{name}"))
        .next()
        .expect(name)
}
/// Beside the title on phones, at the end of the sort row on wide windows.
fn search_button(app: &nova::AppWindow) -> ElementHandle {
    ElementHandle::find_by_element_type_name(app, "LibrarySearchButton")
        .next()
        .expect("search button")
}
fn toggle(app: &nova::AppWindow) {
    search_button(app).mock_single_click(slint::platform::PointerEventButton::Left);
}

#[test]
fn pending_filters_hide_stale_cards_then_reveal_new_results_without_replaying_on_posters() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::pending_filters_hide_stale_cards_then_reveal_new_results_without_replaying_on_posters"
    )) {
        return;
    }
    use slint::{Model, ModelRc, VecModel};
    use std::{cell::Cell, rc::Rc};
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_show_home(false);
    app.set_show_library(true);
    let picks = Rc::new(Cell::new(0));
    let count = picks.clone();
    app.on_library_item_picked(move |_| count.set(count.get() + 1));
    let rows = || {
        ModelRc::new(VecModel::from(vec![nova::MediaCard {
            id: "saved".into(),
            title: "Saved title".into(),
            ..Default::default()
        }]))
    };
    app.set_library(rows());
    app.show().unwrap();
    for (width, list) in [(390, false), (1280, false), (390, true), (1280, true)] {
        app.window().set_size(slint::PhysicalSize::new(width, 844));
        app.set_library_list_view(list);
        app.global::<nova::Anim>().set_enabled(true);
        app.global::<nova::Anim>().set_transitions(true);
        tick(&app, 400);
        let content = element(&app, "library_content");
        let origin = content.absolute_position();
        let card = element(&app, "library_card");
        let position = card.absolute_position();
        let position = slint::LogicalPosition::new(position.x + 20.0, position.y + 20.0);
        app.set_library_view_loading(true);
        tick(&app, 10);
        assert!(
            ElementHandle::find_by_element_id(&app, "LibraryPage::library_card")
                .next()
                .is_none(),
            "old cards must disappear while pending"
        );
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
        assert_eq!(picks.get(), 0, "hidden stale results must not activate");
        assert_eq!(
            ElementHandle::find_by_element_type_name(&app, "Spinner").count(),
            1
        );
        app.set_library(rows());
        app.set_library_view_loading(false);
        tick(&app, 30);
        assert!(content.computed_opacity() > 0.0 && content.computed_opacity() < 1.0);
        assert!(
            content.absolute_position().y > origin.y + 0.5,
            "incoming results rise like Search"
        );
        // Another filter selected during its entrance hides immediately.
        app.set_library_view_loading(true);
        tick(&app, 10);
        app.set_library_view_loading(false);
        tick(&app, 500);
        assert!((content.computed_opacity() - 1.0).abs() < 0.01);
        assert!((content.absolute_position().y - origin.y).abs() < 0.5);
        let model = app.get_library();
        let mut row = model.row_data(0).unwrap();
        row.is_loaded = true;
        model.set_row_data(0, row);
        tick(&app, 20);
        assert!(
            (content.computed_opacity() - 1.0).abs() < 0.01,
            "poster updates must not replay entrance"
        );
        // Category and master switches both settle immediately and stay settled
        // after re-enabling, including the following filter's transition.
        for master in [false, true] {
            app.set_library_view_loading(true);
            tick(&app, 10);
            app.set_library_view_loading(false);
            tick(&app, 30);
            if master {
                app.global::<nova::Anim>().set_enabled(false);
            } else {
                app.global::<nova::Anim>().set_transitions(false);
            }
            tick(&app, 10);
            assert!((content.computed_opacity() - 1.0).abs() < 0.01);
            app.global::<nova::Anim>().set_enabled(true);
            app.global::<nova::Anim>().set_transitions(true);
            tick(&app, 10);
            assert!((content.computed_opacity() - 1.0).abs() < 0.01);
        }
    }
    app.set_library_view_loading(true);
    app.set_library(Default::default());
    tick(&app, 10);
    assert_eq!(
        ElementHandle::find_by_element_type_name(&app, "Spinner").count(),
        1
    );
    app.set_library_view_loading(false);
    tick(&app, 400);
    assert_eq!(
        ElementHandle::find_by_element_type_name(&app, "Spinner").count(),
        0
    );
}
#[test]
fn search_expands_and_fades_then_closes_with_motion_settings_respected() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "search_expands_and_fades_then_closes_with_motion_settings_respected"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_show_home(false);
    app.set_show_library(true);
    app.set_animations(true);
    app.set_anim_transitions(true);
    app.global::<nova::Anim>().set_enabled(true);
    app.global::<nova::Anim>().set_transitions(true);
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.window().show().unwrap();
    tick(&app, 400);
    toggle(&app);
    let mut grew = false;
    let mut faded = false;
    for _ in 0..35 {
        tick(&app, 10);
        if let Some(panel) =
            ElementHandle::find_by_element_id(&app, "LibraryPage::library_search_reveal").next()
        {
            grew |= panel.size().height > 0.5 && panel.size().height < 57.5;
            faded |= panel.computed_opacity() > 0.01 && panel.computed_opacity() < 0.99;
        }
    }
    assert!(
        grew,
        "opening must pass through intermediate search heights"
    );
    assert!(faded, "opening must fade through intermediate opacity");
    let panel = element(&app, "library_search_reveal");
    assert!((panel.size().height - 58.0).abs() < 0.5);
    let button = search_button(&app);
    assert!(panel.absolute_position().y >= button.absolute_position().y + button.size().height);
    // Resizing preserves the mounted field and the desktop ordering.
    app.window().set_size(slint::PhysicalSize::new(1280, 900));
    tick(&app, 100);
    let button = search_button(&app);
    assert!(panel.absolute_position().y + panel.size().height <= button.absolute_position().y);
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    tick(&app, 100);
    // Delayed focus still allows typing as soon as the search unfolds.
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: "x".into() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: "x".into() });
    tick(&app, 20);
    assert_eq!(app.get_library_query(), "x");
    // A restored search is visible and retains its query, but the page owns
    // focus so returning from Details does not summon the Android keyboard.
    app.set_is_android(true);
    app.set_touch_menus(true);
    for width in [390, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        tick(&app, 100);
        app.set_modal_visible(true);
        tick(&app, 400);
        app.set_modal_visible(false);
        tick(&app, 400);
        assert!(app.get_library_search_open());
        for event in [
            slint::platform::WindowEvent::KeyPressed { text: "y".into() },
            slint::platform::WindowEvent::KeyReleased { text: "y".into() },
        ] {
            app.window().dispatch_event(event);
        }
        tick(&app, 100);
        assert_eq!(
            app.get_library_query(),
            "x",
            "Detail return leaves editor unfocused"
        );
        element(&app, "library_search_line")
            .mock_single_click(slint::platform::PointerEventButton::Left);
        for event in [
            slint::platform::WindowEvent::KeyPressed { text: "z".into() },
            slint::platform::WindowEvent::KeyReleased { text: "z".into() },
        ] {
            app.window().dispatch_event(event);
        }
        tick(&app, 20);
        assert_ne!(
            app.get_library_query(),
            "x",
            "explicitly tapping Search enables editing again"
        );
        app.set_library_query("x".into());
    }
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    tick(&app, 100);
    let panel = element(&app, "library_search_reveal");
    toggle(&app);
    let mut shrank = false;
    for _ in 0..35 {
        tick(&app, 10);
        shrank |= panel.size().height > 0.5 && panel.size().height < 57.5;
    }
    assert!(
        shrank,
        "closing must pass through intermediate search heights"
    );
    assert!(panel.size().height < 0.5);
    assert!(app.get_library_query().is_empty());
    assert!(!app.get_library_search_open());
    app.set_animations(false);
    // Settings applies the switch to the shared animation global in Rust.
    app.global::<nova::Anim>().set_enabled(false);
    tick(&app, 20);
    toggle(&app);
    tick(&app, 20);
    assert!(
        (panel.size().height - 58.0).abs() < 0.5,
        "motion disabled must open immediately"
    );
    toggle(&app);
    tick(&app, 20);
    assert!(
        panel.size().height < 0.5,
        "motion disabled must close immediately"
    );
}
