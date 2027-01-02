//! A title opened over another one keeps its episode list laid out and scrollable.
use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition, VecModel};
use std::{rc::Rc, time::Duration};

fn settle() {
    for _ in 0..10 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    }
}

#[track_caller]
fn top(app: &nova::AppWindow, id: &str) -> f32 {
    ElementHandle::find_by_element_id(app, id)
        .next()
        .expect(id)
        .absolute_position()
        .y
}

fn episodes(count: usize) -> slint::ModelRc<nova::EpisodeRow> {
    Rc::new(VecModel::from(
        (0..count)
            .map(|i| nova::EpisodeRow {
                text: format!("Episode {i}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    ))
    .into()
}

#[test]
fn a_title_opened_over_another_scrolls_through_its_episodes() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "a_title_opened_over_another_scrolls_through_its_episodes"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_modal_visible(true);
    app.set_selected_title("First title".into());
    app.window().set_size(slint::PhysicalSize::new(390, 800));
    app.window().show().unwrap();
    settle();

    app.set_detail_tab(0);
    settle();

    // Picked on Details, the new title leads with Episodes by itself, before
    // its episodes have loaded. It is picked inside a tap, where the page
    // mounts the new tab between two rounds of change handlers.
    app.set_selected_title("Similar title".into());
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerMoved {
            position: LogicalPosition::new(195.0, 600.0),
        });
    settle();
    assert_eq!(app.get_detail_tab(), 3);
    app.set_episode_rows(episodes(12));
    app.set_episode_total(12);
    settle();

    let content = (*app).global::<nova_ui_shared::DetailContent>();
    assert!(
        content.get_episodes_height() > 12.0 * 100.0,
        "the page knows how tall its episodes are: {}",
        content.get_episodes_height()
    );
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position: LogicalPosition::new(195.0, 600.0),
            delta_x: 0.0,
            delta_y: -1000.0,
        });
    settle();
    assert!(content.get_episodes_scroll_y() <= -900.0);
    let toolbar = top(&app, "DetailEpisodesModule::episode_toolbar");
    let view = top(&app, "DetailPage::det_scroll");
    assert!(
        (toolbar - view).abs() < 1.0,
        "the toolbar pins: {toolbar} {view}"
    );
}
