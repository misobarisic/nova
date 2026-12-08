//! Optional detail sections share the production page factory and fit phones.
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::{ComponentHandle, Model, VecModel};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn tap(app: &nova::AppWindow, label: &str) {
    let button = ElementHandle::find_by_accessible_label(app, label)
        .last()
        .unwrap();
    let p = button.absolute_position();
    let s = button.size();
    let position = slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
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
fn uncached_related_cards_stagger_once_but_cached_entry_and_poster_updates_are_immediate() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::uncached_related_cards_stagger_once_but_cached_entry_and_poster_updates_are_immediate"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(900, 2000));
    app.set_show_home(false);
    app.set_detail_tab(6); // More like this: the related cards on every width
    let info = || nova::DetailInfo {
        related: Rc::new(VecModel::from(vec![
            nova::DetailActionRow {
                title: "First result".into(),
                target: "first".into(),
                ..Default::default()
            },
            nova::DetailActionRow {
                title: "Second result".into(),
                target: "second".into(),
                ..Default::default()
            },
        ]))
        .into(),
        ..Default::default()
    };
    app.set_selected_details(info());
    app.set_modal_visible(true);
    app.show().unwrap();
    let tick = |ms| {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    };
    tick(500);
    app.global::<nova::Anim>().set_enabled(true);
    app.global::<nova::Anim>().set_transitions(true);
    let positions = || {
        ElementHandle::find_by_element_id(&app, "DetailRelatedPoster::reveal_layer")
            .map(|item| {
                let _ = item.size();
                item.absolute_position().y
            })
            .collect::<Vec<_>>()
    };
    let cached = positions();
    assert_eq!(cached.len(), 2);
    tick(100);
    assert_eq!(positions(), cached, "cached content never starts hidden");

    app.set_selected_details(Default::default());
    tick(50);
    app.set_selected_details(info());
    let content = (*app).global::<nova_ui_shared::DetailContent>();
    content.set_similar_reveal_request(content.get_similar_reveal_request() + 1);
    tick(1);
    let initial = positions();
    tick(40);
    let _ = positions();
    tick(100);
    let midway = positions();
    tick(700);
    let settled = positions();
    assert!(
        initial[0] > settled[0] + 10.0,
        "fresh cards start 12px below their final position: {initial:?} → {midway:?} → {settled:?}"
    );
    assert!(
        midway[0] < initial[0] - 0.5 && midway[0] > settled[0] + 0.5,
        "fresh cards slide in over time"
    );
    assert!(
        midway[1] - settled[1] > midway[0] - settled[0],
        "second card follows the Home-style stagger"
    );

    let fresh = info();
    let rows = fresh
        .related
        .as_any()
        .downcast_ref::<VecModel<nova::DetailActionRow>>()
        .unwrap();
    let mut row = rows.row_data(0).unwrap();
    row.is_loaded = true;
    rows.set_row_data(0, row);
    app.set_selected_details(fresh);
    tick(10);
    assert_eq!(
        positions(),
        settled,
        "poster/model updates do not restart the entrance"
    );
    app.set_detail_tab(3);
    tick(100);
    app.set_detail_tab(6);
    tick(1);
    assert_eq!(
        positions(),
        settled,
        "returning to the related cards does not replay a prior request"
    );
    app.set_selected_details(Default::default());
    tick(50);
    app.set_selected_details(info());
    app.global::<nova::Anim>().set_enabled(false);
    content.set_similar_reveal_request(content.get_similar_reveal_request() + 1);
    tick(1);
    assert_eq!(positions(), settled, "reduced motion publishes immediately");
}

#[test]
fn rich_sections_fit_resize_dispatch_and_clear_with_sparse_titles() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::rich_sections_fit_resize_dispatch_and_clear_with_sparse_titles"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.set_show_home(false);
    app.set_modal_visible(true);
    app.set_detail_tab(0);
    app.set_selected_title("Example".into());
    app.global::<nova::Anim>().set_enabled(false);
    let action = |title: &str, subtitle: &str, target: &str| nova::DetailActionRow {
        title: title.into(),
        subtitle: subtitle.into(),
        target: target.into(),
        ..Default::default()
    };
    app.set_selected_details(nova::DetailInfo {
        facts: Rc::new(VecModel::from(vec![
            action("Runtime", "120 min", ""),
            action("IMDb rating", "8.2", ""),
            action("Country", "A country with a long display name", ""),
        ]))
        .into(),
        cast: Rc::new(VecModel::from(vec![
            "An exceptionally long actor name".into(),
            "Second actor".into(),
        ]))
        .into(),
        directors: Rc::new(VecModel::from(vec!["Director name".into()])).into(),
        trailers: Rc::new(VecModel::from(vec![
            action(
                "Official trailer",
                "Opens in your browser",
                "https://example.org/trailer",
            ),
            action(
                "Teaser",
                "Opens in your browser",
                "https://example.org/teaser",
            ),
        ]))
        .into(),
        related: Rc::new(VecModel::from(vec![action(
            "Related title with a long descriptive name",
            "2024",
            "related",
        )]))
        .into(),
        ..Default::default()
    });
    let called = Rc::new(RefCell::new(None));
    let sink = called.clone();
    app.on_detail_extra_picked(move |kind, target| {
        *sink.borrow_mut() = Some((kind, target.to_string()))
    });
    app.show().unwrap();
    for (width, height) in [(360, 800), (760, 390), (1280, 900)] {
        app.set_detail_tab(0);
        app.window().set_size(slint::PhysicalSize::new(width, 5000));
        for _ in 0..10 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        }
        // Introspection excludes clipped elements. Measure the full overview
        // first, then verify the same sections are reachable by scrolling a
        // real phone/landscape viewport.
        let panel = ElementHandle::find_by_element_id(&app, "DetailPage::extras_content")
            .next()
            .expect("rich overview panel");
        assert!(panel.size().height > 100.0);
        for element in panel
            .query_descendants()
            .match_predicate(|_: &ElementHandle| true)
            .find_all()
        {
            let p = element.absolute_position();
            let s = element.size();
            assert!(
                p.x >= -1.0 && p.x + s.width <= width as f32 + 1.0,
                "{:?} overflows at {width}: {p:?} {s:?}",
                element.type_name()
            );
        }
        assert!(
            ElementHandle::find_by_accessible_label(&app, "Official trailer")
                .next()
                .is_some()
        );
        if width == 360 {
            assert!(
                ElementHandle::find_by_accessible_label(&app, "Teaser")
                    .next()
                    .is_none()
            );
            tap(&app, "More trailers");
            for _ in 0..10 {
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            }
            assert!(
                ElementHandle::find_by_accessible_label(&app, "Teaser")
                    .next()
                    .is_some()
            );
        }
        // Wide layouts keep similar titles on their own tab.
        let own_tab = ElementHandle::find_by_accessible_label(&app, "Cast & crew")
            .next()
            .is_some();
        if own_tab {
            app.set_detail_tab(6);
        }
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        (*app)
            .global::<nova_ui_shared::DetailContent>()
            .invoke_scroll_list_to_top(100_000.0);
        for _ in 0..10 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        }
        assert!(
            ElementHandle::find_by_accessible_label(
                &app,
                "Related title with a long descriptive name"
            )
            .next()
            .is_some()
        );
        let related = ElementHandle::find_by_accessible_label(
            &app,
            "Related title with a long descriptive name",
        )
        .find(|element| element.accessible_role() == Some(AccessibleRole::Button))
        .unwrap();
        let related_size = related.size();
        let content = (*app).global::<nova_ui_shared::DetailContent>();
        let offset = content.invoke_scroll_y();
        // On its own tab a single related card may fit without scrolling.
        assert!(offset < 0.0 || (own_tab && offset <= 0.0));
        content.invoke_scroll_list_to_top(-100_000.0);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        assert!(content.invoke_scroll_y().abs() < 1.0);
        content.invoke_restore_scroll_y(offset);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        assert!((content.invoke_scroll_y() - offset).abs() < 1.0);
        assert!(
            related_size.width < width as f32 / 1.8,
            "related poster button {:?} at viewport {width}: {related_size:?}",
            related.type_name()
        );
        assert!(
            related_size.height > related_size.width * 1.5,
            "related poster button {:?} at viewport {width}: {related_size:?}",
            related.type_name()
        );
        tap(&app, "Related title with a long descriptive name");
        assert_eq!(
            *called.borrow(),
            Some((2, "related".into())),
            "related tap at {width}: {:?} {related_size:?}",
            related.absolute_position()
        );
    }
    app.set_detail_tab(0);
    app.window().set_size(slint::PhysicalSize::new(360, 5000));
    (*app)
        .global::<nova_ui_shared::DetailContent>()
        .invoke_scroll_list_to_top(-100_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
    let viewport = || {
        ElementHandle::find_by_element_id(&app, "DetailExtrasPanel::trailer_viewport")
            .next()
            .unwrap()
    };
    let expanded_height = viewport().size().height;
    // Establish the collapsed measurement without motion, then exercise both
    // directions with mock time rather than only checking the final rows.
    tap(&app, "Show less");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
    let collapsed_height = viewport().size().height;
    assert!(expanded_height > collapsed_height + 40.0);
    app.global::<nova::Anim>().set_enabled(true);
    app.global::<nova::Anim>().set_transitions(true);
    tap(&app, "More trailers");
    let _ = viewport().size();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    let midway = viewport().size().height;
    assert!(midway > collapsed_height + 1.0 && midway < expanded_height - 1.0);
    let teaser = ElementHandle::find_by_accessible_label(&app, "Teaser")
        .next()
        .unwrap();
    assert!(teaser.computed_opacity() > 0.0 && teaser.computed_opacity() < 1.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    assert!((viewport().size().height - expanded_height).abs() < 1.0);
    tap(&app, "Show less");
    let _ = viewport().size();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    let midway = viewport().size().height;
    assert!(midway > collapsed_height + 1.0 && midway < expanded_height - 1.0);
    app.global::<nova::Anim>().set_transitions(false);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert!((viewport().size().height - collapsed_height).abs() < 1.0);
    tap(&app, "More trailers");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert!((viewport().size().height - expanded_height).abs() < 1.0);
    app.global::<nova::DetailBridge>()
        .invoke_detail_extra_picked(1, "https://example.org/trailer".into());
    assert_eq!(
        *called.borrow(),
        Some((1, "https://example.org/trailer".into()))
    );
    app.set_selected_details(Default::default());
    for _ in 0..10 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    }
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Official trailer")
            .next()
            .is_none()
    );
    app.on_related_detail_back(|| true);
    app.invoke_detail_bridge_back();
    assert!(
        app.get_modal_visible(),
        "a nested detail return retains the shell"
    );
    app.on_related_detail_back(|| false);
    app.invoke_detail_bridge_back();
    assert!(
        !app.get_modal_visible(),
        "the final Back returns to the catalog"
    );
}

fn attribution_settle(app: &nova::AppWindow) {
    for _ in 0..10 {
        for element in i_slint_backend_testing::ElementQuery::from_root(app)
            .match_predicate(|_| true)
            .find_all()
        {
            let _ = (element.absolute_position(), element.size());
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
    }
}
fn recommendation_info(credit: bool, count: usize) -> nova::DetailInfo {
    let titles = ["Arrival", "Moon", "Contact", "Solaris", "Interstellar"];
    nova::DetailInfo {
        related_tmdb: credit,
        related: Rc::new(VecModel::from(
            titles
                .into_iter()
                .take(count)
                .map(|title| nova::DetailActionRow {
                    title: title.into(),
                    subtitle: "Movie".into(),
                    target: title.into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
        ..Default::default()
    }
}

#[test]
fn tmdb_credit_follows_nonempty_related_cards_and_stays_below_them() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::tmdb_credit_follows_nonempty_related_cards_and_stays_below_them"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    app.global::<nova::Anim>().set_enabled(false);
    app.set_show_home(false);
    app.set_modal_visible(true);
    app.set_detail_tab(6); // More like this: the related cards on every width
    app.set_detail_is_movie(true);
    app.set_selected_title("Arrival".into());
    app.show().unwrap();
    for width in [320, 390, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 2400));
        app.window()
            .dispatch_event(slint::platform::WindowEvent::Resized {
                size: slint::LogicalSize::new(width as f32, 2400.0),
            });
        for (language, label) in [("en", "Powered by TMDB"), ("hr", "Podaci: TMDB")] {
            slint::select_bundled_translation(language).unwrap();
            for (credit, count) in [(true, 2), (false, 2), (true, 0)] {
                app.set_selected_details(recommendation_info(credit, count));
                attribution_settle(&app);
                let footer = ElementHandle::find_by_accessible_label(&app, label).next();
                if !credit || count == 0 {
                    assert!(
                        footer.is_none(),
                        "fallback/empty detail must not claim TMDB credit"
                    );
                    continue;
                }
                let footer = footer.expect("trusted nonempty related titles get attribution");
                let p = footer.absolute_position();
                let size = footer.size();
                let panel = ElementHandle::find_by_element_id(&app, "DetailPage::extras_content")
                    .next()
                    .unwrap();
                let origin = panel.absolute_position();
                let bounds = panel.size();
                assert!(
                    p.x >= origin.x - 0.5 && p.x + size.width <= origin.x + bounds.width + 0.5,
                    "{width}px attribution stays inside its detail section"
                );
                let bottom = ElementHandle::find_by_element_type_name(&app, "DetailRelatedPoster")
                    .map(|card| card.absolute_position().y + card.size().height)
                    .fold(0.0, f32::max);
                assert!(
                    p.y >= bottom + 10.0,
                    "{width}px credit must sit below all related cards"
                );
                assert!(p.y + size.height <= origin.y + bounds.height + 0.5);
            }
        }
    }
    slint::select_bundled_translation("en").unwrap();
}

#[test]
#[cfg(feature = "desktop")]
#[ignore = "requires a display; optional native recommendation attribution preview"]
fn render_tmdb_detail_footer_previews() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::render_tmdb_detail_footer_previews"
    )) {
        return;
    }
    let app = nova::AppWindow::new().unwrap();
    nova_ui::initialize_fonts(app.window());
    nova_ui::apply_theme(&app, false);
    app.global::<nova::Anim>().set_enabled(false);
    app.set_show_home(false);
    app.set_modal_visible(true);
    app.set_detail_tab(0);
    app.set_detail_is_movie(true);
    app.set_selected_title("Science fiction discoveries".into());
    app.set_selected_details(recommendation_info(true, 2));
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.show().unwrap();
    let stage = Rc::new(std::cell::Cell::new(0));
    let phase = stage.clone();
    let weak = app.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(650),
        move || {
            let app = weak.upgrade().unwrap();
            if matches!(phase.get(), 0 | 2) {
                (*app)
                    .global::<nova_ui_shared::DetailContent>()
                    .invoke_scroll_list_to_top(100_000.0);
                phase.set(phase.get() + 1);
                return;
            }
            let (width, height, name) = if phase.get() == 1 {
                (390, 844, "tmdb-detail-footer-phone")
            } else {
                (1280, 800, "tmdb-detail-footer-desktop")
            };
            let footer = ElementHandle::find_by_accessible_label(&app, "Powered by TMDB")
                .next()
                .expect("visible recommendation attribution");
            let pos = footer.absolute_position();
            assert!(pos.x >= 0.0 && pos.x + footer.size().width <= width as f32 + 0.5);
            assert!(pos.y >= 0.0 && pos.y + footer.size().height <= height as f32 + 0.5);
            let pixels = app.window().take_snapshot().unwrap();
            assert_eq!((pixels.width(), pixels.height()), (width, height));
            if let Some(dir) = std::env::var_os("NOVA_FEATURE_PREVIEW_DIR") {
                std::fs::create_dir_all(&dir).unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(dir).join(format!("{name}.png")),
                    pixels.as_bytes(),
                    pixels.width(),
                    pixels.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            if phase.get() == 1 {
                app.window().set_size(slint::PhysicalSize::new(1280, 800));
                app.set_selected_details(recommendation_info(true, 5));
                phase.set(2);
            } else {
                slint::quit_event_loop().unwrap();
            }
        },
    );
    app.run().unwrap();
}
