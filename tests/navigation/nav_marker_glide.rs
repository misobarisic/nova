//! Desktop navigation markers and flat phone labels remain aligned through
//! page switches and detail round trips. The rail circle must stay centered
//! on its item; every phone label must stay centered below its icon.
//! One test function: the testing backend initializes once per process.

use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

fn after(ms: u64, body: impl FnOnce() + 'static) {
    slint::Timer::single_shot(std::time::Duration::from_millis(ms), body);
}

/// Centres of the elements of exactly `w`x`h` that satisfy `keep`.
fn centres(
    app: &nova::AppWindow,
    w: f32,
    h: f32,
    keep: impl Fn(f32, f32) -> bool,
) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = ElementQuery::from_root(app)
        .match_predicate(|_: &ElementHandle| true)
        .find_all()
        .into_iter()
        .filter_map(|e| {
            let s = e.size();
            if (s.width - w).abs() > 0.5 || (s.height - h).abs() > 0.5 {
                return None;
            }
            let p = e.absolute_position();
            let (cx, cy) = (p.x + s.width / 2.0, p.y + s.height / 2.0);
            keep(cx, cy).then_some((cx, cy))
        })
        .collect();
    out.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap()
            .then(a.1.partial_cmp(&b.1).unwrap())
    });
    out
}

/// The rail lives in the left 76px column; the bottom bar in the last 100px.
const RAIL: fn(f32, f32) -> bool = |cx, cy| cx < 82.0 && cy < 420.0;

/// The labelled rail puts the icon above its label, so the marker centres on
/// the whole item (icon and label) rather than on the icon.
fn rail_icons(app: &nova::AppWindow) -> Vec<(f32, f32)> {
    let mut items: Vec<(f32, f32)> = ElementHandle::find_by_element_type_name(app, "SideItem")
        .map(|e| {
            let p = e.absolute_position();
            let s = e.size();
            (p.x + s.width / 2.0, p.y + s.height / 2.0)
        })
        .collect();
    items.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
    items
}

fn rail_dots(app: &nova::AppWindow) -> Vec<(f32, f32)> {
    centres(app, 64.0, 56.0, RAIL)
}

fn bar_icons(app: &nova::AppWindow, height: f32) -> Vec<(f32, f32)> {
    centres(app, 24.0, 24.0, move |_, cy| cy > height - 100.0)
}

fn bar_labels(app: &nova::AppWindow, height: f32) -> Vec<(f32, f32)> {
    assert!(
        ElementHandle::find_by_element_id(app, "BottomNav::marker_dot")
            .next()
            .is_none()
    );
    ["home", "discover", "library", "downloads", "more"]
        .into_iter()
        .filter_map(|name| {
            let e = ElementHandle::find_by_element_id(app, &format!("BottomNav::label_{name}"))
                .next()?;
            let p = e.absolute_position();
            let s = e.size();
            let center = (p.x + s.width / 2.0, p.y + s.height / 2.0);
            (center.1 > height - 120.0).then_some(center)
        })
        .collect()
}

/// The marker must sit on `index`'s item: its centre matches that item's icon
/// centre in the given axis (`true` = the rail, where the axis is y).
fn check_marker(
    label: &str,
    icons: &[(f32, f32)],
    dots: &[(f32, f32)],
    index: usize,
    vertical: bool,
    failures: &Rc<RefCell<Vec<String>>>,
) {
    let expected = if vertical { 6 } else { 5 };
    if icons.len() != expected {
        failures.borrow_mut().push(format!(
            "{label}: expected {expected} nav icons, found {}",
            icons.len()
        ));
        return;
    }
    let icon = icons[index];
    let axis = |p: (f32, f32)| if vertical { p.1 } else { p.0 };
    // Rail items have a focus ring as well as the shared selection marker.
    // On phones, the supplied centers belong to the labels.
    let on_item = dots
        .iter()
        .filter(|d| (axis(**d) - axis(icon)).abs() < 1.0)
        .count();
    if on_item == 0 {
        failures.borrow_mut().push(format!(
            "{label}: no marker on item {index} (icon centre {:.1}, markers {:?})",
            axis(icon),
            dots.iter().map(|d| axis(*d)).collect::<Vec<_>>()
        ));
    } else if vertical && on_item < 2 {
        failures.borrow_mut().push(format!(
            "{label}: expected the marker next to the item's own ring on item {index}, found {on_item}"
        ));
    }
    // Nothing may sit between the item slots: that is the mis-centred marker.
    let slots: Vec<f32> = icons.iter().map(|i| axis(*i)).collect();
    for dot in dots {
        let a = axis(*dot);
        if !slots.iter().any(|s| (a - s).abs() < 1.0) {
            failures.borrow_mut().push(format!(
                "{label}: a rail marker sits at {a:.1}, off the item slots {slots:?}"
            ));
        }
    }
}

#[test]
fn nav_marker_is_centred_and_lands_on_the_picked_item() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "nav_marker_is_centred_and_lands_on_the_picked_item"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_system_time();

    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(1100, 800));
    app.window().show().unwrap();
    // The backend switches pages by publishing the section it leaves first.
    app.global::<nova::NavState>().set_from(0);
    app.set_show_home(false);
    app.set_show_settings(true);

    let failures: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let f = failures.clone();

    let app1 = app.as_weak();
    after(700, move || {
        let app = app1.upgrade().unwrap();
        check_marker(
            "rail settings",
            &rail_icons(&app),
            &rail_dots(&app),
            5,
            true,
            &f,
        );

        // Leave with the opposite switch (Settings → Home), as the backend does.
        app.global::<nova::NavState>().set_from(3);
        app.set_show_settings(false);
        app.set_show_home(true);
        let f2 = f.clone();
        let app2 = app.as_weak();
        after(700, move || {
            let app = app2.upgrade().unwrap();
            check_marker(
                "rail home",
                &rail_icons(&app),
                &rail_dots(&app),
                0,
                true,
                &f2,
            );

            // Narrow: the flat bar aligns each label under its icon.
            app.window().set_size(slint::PhysicalSize::new(360, 800));
            app.global::<nova::NavState>().set_from(0);
            app.set_show_home(false);
            app.set_show_library(true);
            let f3 = f2.clone();
            let app3 = app.as_weak();
            after(700, move || {
                let app = app3.upgrade().unwrap();
                let h = app.window().size().height as f32;
                check_marker(
                    "bar library",
                    &bar_icons(&app, h),
                    &bar_labels(&app, h),
                    2,
                    false,
                    &f3,
                );

                // A non-nav rebuild (the detail modal) must not shift it.
                app.set_modal_visible(true);
                let f4 = f3.clone();
                let app4 = app.as_weak();
                after(400, move || {
                    let app = app4.upgrade().unwrap();
                    app.set_modal_visible(false);
                    let f5 = f4.clone();
                    let app5 = app.as_weak();
                    after(700, move || {
                        let app = app5.upgrade().unwrap();
                        let h = app.window().size().height as f32;
                        check_marker(
                            "bar library after modal",
                            &bar_icons(&app, h),
                            &bar_labels(&app, h),
                            2,
                            false,
                            &f5,
                        );

                        // Navigation feedback stays in the icon.
                        slint::quit_event_loop().unwrap();
                    });
                });
            });
        });
    });

    slint::run_event_loop().unwrap();

    let failures = failures.borrow();
    assert!(
        failures.is_empty(),
        "nav marker failures:\n  {}",
        failures.join("\n  ")
    );
}
