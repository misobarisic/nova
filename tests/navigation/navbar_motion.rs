//! Responsive navigation and icon feedback: desktop highlight snaps, flat phone tabs, actual
//! clicks, interrupted pops, rebuilds and independent motion switches.

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition};
use std::time::Duration;

fn marker(app: &nova::AppWindow, wide: bool) -> ElementHandle {
    if wide {
        ElementHandle::find_by_element_id(app, "SideNav::marker_dot")
            .last()
            .expect("rail marker")
    } else {
        assert!(
            ElementHandle::find_by_element_id(app, "BottomNav::marker_dot")
                .next()
                .is_none(),
            "the flat phone bar has no selection pill"
        );
        // The five-tab phone bar: Home, Discover, Library, Downloads, More.
        let index = if app.get_more_open() {
            4
        } else if app.get_show_home() {
            0
        } else if app.get_show_library() {
            2
        } else if app.get_show_downloads() {
            3
        } else if app.get_show_settings() || app.get_show_about() {
            4
        } else {
            1
        };
        icon(app, false, index)
    }
}

fn center(item: &ElementHandle) -> LogicalPosition {
    let p = item.absolute_position();
    let s = item.size();
    LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0)
}

fn check_marker_shape(item: &ElementHandle, wide: bool) {
    let size = item.size();
    if wide {
        // The labelled Cinema rail: a 64x56 tile behind icon and label.
        assert_eq!(size, slint::LogicalSize::new(64.0, 56.0));
    } else {
        assert!((24.0..=26.0).contains(&size.width));
        assert_eq!(size.height, size.width);
    }
}

fn icon(app: &nova::AppWindow, wide: bool, index: usize) -> ElementHandle {
    let component = if wide { "SideItem" } else { "BottomNav" };
    let name = if wide {
        [
            "icon_home",
            "icon_discover",
            "icon_library",
            "icon_calendar",
            "icon_download",
            "icon_more",
        ][index]
    } else {
        [
            "icon_home",
            "icon_discover",
            "icon_library",
            "icon_downloads",
            "icon_more",
        ][index]
    };
    // The top one: while a page moves in, the navigation held over it.
    ElementHandle::find_by_element_id(app, &format!("{component}::{name}"))
        .last()
        .expect("nav icon")
}

fn idle(app: &nova::AppWindow, wide: bool, ms: u64) {
    // A renderer normally evaluates the progress binding every frame.
    for _ in 0..ms {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        let m = marker(app, wide);
        let _ = (m.absolute_position(), m.size());
        for index in 0..if wide { 6 } else { 5 } {
            let _ = icon(app, wide, index).size();
        }
    }
}

fn switch(app: &nova::AppWindow, next: i32) {
    let from = if app.get_more_open() || app.get_show_settings() || app.get_show_about() {
        3
    } else if app.get_show_home() {
        0
    } else if app.get_show_library() {
        2
    } else {
        1
    };
    if from != next {
        app.global::<nova::NavState>().set_from(from);
    }
    app.set_more_open(false);
    app.set_show_about(next == 5);
    app.set_show_home(next == 0);
    app.set_show_library(next == 2);
    app.set_show_settings(next == 4);
    app.set_more_open(next == 3);
    app.set_show_calendar(false);
    app.set_show_downloads(false);
}

fn switch_calendar_or_download(app: &nova::AppWindow, calendar: bool) {
    app.set_more_open(false);
    app.set_show_home(false);
    app.set_show_library(false);
    app.set_show_settings(false);
    app.set_show_about(false);
    app.set_show_calendar(calendar);
    app.set_show_downloads(!calendar);
}

fn click(app: &nova::AppWindow, wide: bool, index: usize) {
    let item = if wide {
        ElementHandle::find_by_element_type_name(app, "SideItem")
            .nth(index)
            .unwrap()
    } else {
        let id = [
            "BottomNav::tab_home",
            "BottomNav::tab_discover",
            "BottomNav::tab_library",
            "BottomNav::tab_downloads",
            "BottomNav::tab_more",
        ][index];
        ElementHandle::find_by_element_id(app, id).next().unwrap()
    };
    click_at(app, center(&item));
}

fn click_at(app: &nova::AppWindow, position: LogicalPosition) {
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

#[test]
fn nav_icons_pop_while_highlights_snap() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "nav_icons_pop_while_highlights_snap"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.window().show().unwrap();
    let weak = app.as_weak();
    app.on_home_picked(move || switch(&weak.upgrade().unwrap(), 0));
    let weak = app.as_weak();
    app.on_discover_picked(move || switch(&weak.upgrade().unwrap(), 1));
    let weak = app.as_weak();
    app.on_library_picked(move || switch(&weak.upgrade().unwrap(), 2));
    let weak = app.as_weak();
    app.on_settings_picked(move || switch(&weak.upgrade().unwrap(), 4));
    let weak = app.as_weak();
    app.on_about_picked(move || switch(&weak.upgrade().unwrap(), 5));
    let weak = app.as_weak();
    app.global::<nova::NavState>()
        .on_calendar_picked(move || weak.upgrade().unwrap().invoke_navigate_section(4));
    let weak = app.as_weak();
    app.global::<nova::NavState>()
        .on_downloads_picked(move || weak.upgrade().unwrap().invoke_navigate_section(5));

    let weak = app.as_weak();
    app.on_calendar_picked(move || switch_calendar_or_download(&weak.upgrade().unwrap(), true));
    let weak = app.as_weak();
    app.on_downloads_picked(move || switch_calendar_or_download(&weak.upgrade().unwrap(), false));

    for wide in [true, false] {
        let anim = app.global::<nova::Anim>();
        anim.set_enabled(true);
        anim.set_nav_slide(true);
        switch(&app, 0);
        app.window()
            .set_size(slint::PhysicalSize::new(if wide { 1100 } else { 360 }, 800));
        idle(&app, wide, 400);
        let axis = |p: LogicalPosition| if wide { p.y } else { p.x };
        let home = axis(center(&marker(&app, wide)));
        let target = if wide { 5 } else { 2 };
        click(&app, wide, target);
        // The page switch is immediate, even while feedback is in flight.
        assert!(if wide {
            app.get_more_open()
        } else {
            app.get_show_library()
        });
        idle(&app, wide, 1);
        let selected = center(&marker(&app, wide));
        assert!(
            axis(selected) > home,
            "highlight snaps to the destination immediately"
        );
        check_marker_shape(&marker(&app, wide), wide);
        idle(&app, wide, 90);
        assert_eq!(
            center(&marker(&app, wide)),
            selected,
            "highlight never travels"
        );
        let size = icon(&app, wide, target).size().width;
        assert!(
            size > 24.5 && size <= 26.0,
            "selected icon pops: wide={wide}, size={size}"
        );
        for index in 0..if wide { 6 } else { 5 } {
            if index != target {
                assert_eq!(icon(&app, wide, index).size().width, 24.0);
            }
        }

        // Interrupt a pop with a new click: only the incoming icon animates.
        click(&app, wide, 1);
        assert!(!app.get_show_settings() && !app.get_show_home());
        idle(&app, wide, 1);
        assert_eq!(icon(&app, wide, target).size().width, 24.0);
        let discover = axis(center(&marker(&app, wide)));
        assert!(discover > home && discover < axis(selected));
        idle(&app, wide, 90);
        assert!(
            icon(&app, wide, 1).size().width > 24.5,
            "incoming icon pops"
        );
        idle(&app, wide, 400);
        let settled = marker(&app, wide);
        check_marker_shape(&settled, wide);
        assert_eq!(icon(&app, wide, 1).size().width, 24.0);
        // Clicking the already selected item does not replay feedback.
        click(&app, wide, 1);
        idle(&app, wide, 90);
        assert_eq!(icon(&app, wide, 1).size().width, 24.0);

        app.set_modal_visible(true);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
        app.set_modal_visible(false);
        idle(&app, wide, 1);
        assert!(
            (axis(center(&marker(&app, wide))) - discover).abs() < 0.5,
            "returning from detail must not replay motion"
        );
        idle(&app, wide, 90);
        assert_eq!(icon(&app, wide, 1).size().width, 24.0);

        for (enabled, nav) in [(true, false), (false, true)] {
            anim.set_enabled(enabled);
            anim.set_nav_slide(nav);
            click(&app, wide, 0);
            idle(&app, wide, 1);
            idle(&app, wide, 90);
            let m = marker(&app, wide);
            assert!((axis(center(&m)) - home).abs() < 0.5);
            check_marker_shape(&m, wide);
            assert_eq!(icon(&app, wide, 0).size().width, 24.0);
            click(&app, wide, 1);
            idle(&app, wide, 1);
        }

        anim.set_enabled(true);
        anim.set_nav_slide(true);
        click(&app, wide, 0);
        idle(&app, wide, 90);
        assert!(icon(&app, wide, 0).size().width > 24.5);
        anim.set_nav_slide(false);
        idle(&app, wide, 1);
        assert!(
            (axis(center(&marker(&app, wide))) - home).abs() < 0.5,
            "disabling feedback must not move the highlight"
        );
        assert_eq!(icon(&app, wide, 0).size().width, 24.0);
    }

    // The dedicated wide Calendar and Downloads icons use the same vector
    // sizing and incoming-item feedback as the other rail destinations.
    let anim = app.global::<nova::Anim>();
    anim.set_enabled(true);
    anim.set_nav_slide(true);
    switch(&app, 0);
    app.window().set_size(slint::PhysicalSize::new(1100, 800));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
    click(&app, true, 3);
    assert!(app.get_show_calendar());
    idle(&app, true, 90);
    assert!(icon(&app, true, 3).size().width > 24.5);
    idle(&app, true, 300);
    assert_eq!(icon(&app, true, 3).size().width, 24.0);
    click(&app, true, 4);
    assert!(app.get_show_downloads());
    idle(&app, true, 90);
    assert!(icon(&app, true, 4).size().width > 24.5);
    idle(&app, true, 300);
    assert_eq!(icon(&app, true, 4).size().width, 24.0);

    // Padded page hosts and Home's edge-to-edge host must produce the same
    // full-width bar. Cutouts protect the labels rather than inset the panel.
    app.global::<nova::Anim>().set_enabled(false);
    i_slint_core::window::WindowInner::from_pub(app.window()).set_window_item_safe_area(
        i_slint_core::lengths::LogicalEdges::new(28.0, 16.0, 12.0, 8.0),
    );
    for width in [320, 390, 620] {
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        for scroll_page in [false, true] {
            app.set_discover_scroll_page(scroll_page);
            for page in 0..3 {
                switch(&app, page);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
                let panel = ElementHandle::find_by_element_id(&app, "BottomNav::pill")
                    .next()
                    .unwrap();
                assert!(panel.absolute_position().x.abs() < 0.5);
                assert!((panel.size().width - width as f32).abs() < 0.5);
                assert!(
                    (panel.absolute_position().y + panel.size().height - 900.0).abs() < 0.5,
                    "bottom bar must reach the window edge on page {page}"
                );
                for name in ["home", "discover", "library", "downloads", "more"] {
                    let label = ElementHandle::find_by_element_id(
                        &app,
                        &format!("BottomNav::label_{name}"),
                    )
                    .next()
                    .unwrap();
                    let p = label.absolute_position();
                    let size = label.size();
                    assert!(p.x >= 12.0);
                    assert!(p.x + size.width <= width as f32 - 8.0);
                    // The transparent panel includes a decorative fade above
                    // the controls; labels must stay inside their tab targets.
                    let target =
                        ElementHandle::find_by_element_id(&app, &format!("BottomNav::tab_{name}"))
                            .next()
                            .unwrap();
                    assert!(p.y >= target.absolute_position().y);
                    assert!(
                        p.y + size.height <= target.absolute_position().y + target.size().height
                    );
                }
            }
        }
    }
    // Exercise the phone boundary and wide sizes in both directions on every
    // host. The left rail stays a fixed 76px labelled column even on large windows.
    for width in [699, 700, 1199, 1200, 1600, 1199, 699] {
        app.window().set_size(slint::PhysicalSize::new(width, 900));
        for scroll_page in [false, true] {
            app.set_discover_scroll_page(scroll_page);
            for page in 0..6 {
                switch(&app, page);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
                let labels = ElementHandle::find_by_element_id(&app, "SideItem::side_label")
                    .collect::<Vec<_>>();
                if width < 700 {
                    assert!(labels.is_empty());
                    assert!(
                        ElementHandle::find_by_element_type_name(&app, "SideNav")
                            .next()
                            .is_none()
                    );
                    assert_eq!(
                        ElementHandle::find_by_element_type_name(&app, "BottomNav")
                            .next()
                            .is_some(),
                        page < 4,
                        "Settings and About hide the phone bar throughout their pages"
                    );
                    continue;
                }
                assert!(
                    ElementHandle::find_by_element_type_name(&app, "BottomNav")
                        .next()
                        .is_none()
                );
                let panel = ElementHandle::find_by_element_id(&app, "SideNav::panel")
                    .next()
                    .unwrap();
                assert_eq!(panel.absolute_position(), LogicalPosition::new(12.0, 28.0));
                // The Cinema rail: 76px, labelled, a 64x56 accent-wash tile.
                assert_eq!(panel.size().width, 76.0);
                let highlight = marker(&app, true);
                assert_eq!(highlight.size(), slint::LogicalSize::new(64.0, 56.0));
                assert!(highlight.absolute_position().x >= panel.absolute_position().x);
                assert!(
                    highlight.absolute_position().x + highlight.size().width
                        <= panel.absolute_position().x + panel.size().width
                );
                let active_slot = if page == 0 {
                    0
                } else if page == 1 {
                    1
                } else if page == 2 {
                    2
                } else {
                    5
                };
                let item = ElementHandle::find_by_element_type_name(&app, "SideItem")
                    .nth(active_slot)
                    .unwrap();
                assert!((center(&highlight).y - center(&item).y).abs() < 0.5);
                assert_eq!(labels.len(), 6, "the rail labels every destination");
            }
        }
        if width >= 700 {
            switch(&app, 0);
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            click(&app, true, 5);
            assert!(
                app.get_more_open(),
                "the compact rail opens the full More page"
            );
        }
    }
}

#[test]
fn transparent_bar_overlays_content_and_keeps_navigation_reachable() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "transparent_bar_overlays_content_and_keeps_navigation_reachable"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.global::<nova::Anim>().set_enabled(false);
    app.show().unwrap();
    switch(&app, 0);
    idle(&app, false, 20);
    app.set_transparent_navbar(false);
    nova_ui::apply_theme(&app, false);
    idle(&app, false, 20);
    let before = center(&icon(&app, false, 0));
    let content_height = || {
        ElementHandle::find_by_element_id(&app, "HomePage::content_host")
            .next()
            .unwrap()
            .size()
            .height
    };
    let opaque_height = content_height();
    app.set_transparent_navbar(true);
    nova_ui::apply_theme(&app, false);
    idle(&app, false, 20);
    assert!((content_height() - opaque_height - 68.0).abs() < 0.5);
    assert!((center(&icon(&app, false, 0)).y - before.y).abs() < 0.5);
    // Exercise real hit testing through the zero-height layout slot.
    click(&app, false, 4);
    idle(&app, false, 20);
    assert!(app.get_more_open());
    app.set_kb_active(true);
    app.set_more_choice(6);
    app.set_more_choice(7);
    idle(&app, false, 20);
    let about = ElementHandle::find_by_accessible_label(&app, "About")
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
        .unwrap();
    assert!(about.absolute_position().y + about.size().height <= 844.0 - 68.0 + 0.5);
    click(&app, false, 0);
    idle(&app, false, 20);
    assert!(app.get_show_home() && !app.get_more_open());
    app.set_transparent_navbar(false);
    nova_ui::apply_theme(&app, false);
    idle(&app, false, 20);
    assert!((content_height() - opaque_height).abs() < 0.5);
}

/// Two see-through bars on top of each other look darker, and brighten when
/// the shell's one goes: only one may ever be drawn.
#[test]
fn a_page_change_never_draws_two_bars() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_page_change_never_draws_two_bars"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.show().unwrap();
    switch(&app, 0);
    idle(&app, false, 600);
    let bars = || -> Vec<f32> {
        ElementHandle::find_by_element_id(&app, "BottomNav::pill")
            .map(|bar| bar.computed_opacity())
            .collect()
    };
    assert_eq!(bars(), [1.0]);
    let mut held = 0;
    for tab in [2, 1, 0] {
        click(&app, false, tab);
        for _ in 0..40 {
            let shown = bars();
            held += usize::from(shown.len() == 2);
            assert_eq!(shown.iter().sum::<f32>(), 1.0, "{shown:?} to tab {tab}");
            idle(&app, false, 10);
        }
        assert_eq!(bars(), [1.0]);
    }
    assert!(held > 5, "the bar was never held over a page");
}
