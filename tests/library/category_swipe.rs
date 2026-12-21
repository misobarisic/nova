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
}
