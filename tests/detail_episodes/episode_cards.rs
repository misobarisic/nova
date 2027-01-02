//! Episode cards (still above the text) keep text inside the card and omit empty playback UI.

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, VecModel};
use std::{rc::Rc, time::Duration};

// The grid owns each card's slot; what is drawn lives in its face component.
fn elements(app: &nova::AppWindow, name: &str) -> Vec<ElementHandle> {
    ElementHandle::find_by_element_id(app, &format!("DetailEpisodesModule::{name}"))
        .chain(ElementHandle::find_by_element_id(
            app,
            &format!("EpisodeCardFace::{name}"),
        ))
        .collect()
}

/// Episode list: Cinema, the still with the title and facts under it.
fn use_cinema_cards(app: &nova::AppWindow) {
    app.set_episode_list_style_index(1);
    app.set_episode_title_placement_index(1);
}

#[test]
fn artwork_cards_contain_text_and_only_show_recorded_playback() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "artwork_cards_contain_text_and_only_show_recorded_playback"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    use_cinema_cards(&app);
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.set_modal_visible(true);
    app.set_modal_episodes(true);
    app.set_detail_tab(3);
    app.set_selected_title("Episode cards".into());
    app.set_season_names(Rc::new(VecModel::from(vec!["Season 2".into()])).into());
    app.set_season_combo_idx(0);
    app.set_episode_rows(
        Rc::new(VecModel::from(
            [(false, 0.0), (true, 0.0), (false, 0.45), (true, 1.0)]
                .into_iter()
                .enumerate()
                .map(|(i, (watched, progress))| nova::EpisodeRow {
                    text: "A Friend for This Crimson Demon Girl! With a Very Long Title".into(),
                    details: "As Kazuma notices that Darkness hasn't come back since negotiating with Alderp, Megumin brings in a cat that she found in the street.".into(),
                    ep_no: format!("S2 E{}", i + 1).into(),
                    date: if i == 2 { "" } else { "Apr 19, 2017" }.into(),
                    runtime: if i == 0 || i == 2 { "23m" } else { "" }.into(),
                    watched,
                    progress,
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    app.window().show().unwrap();
    // Keep every card footer visible below the taller search toolbar; the
    // accessibility query excludes children clipped outside the viewport.
    for (tv, width) in [
        (false, 320),
        (false, 390),
        (false, 620),
        (false, 1280),
        (true, 960),
        (true, 1920),
    ] {
        app.global::<nova::InterfaceStyle>().set_tv(tv);
        app.window().set_size(slint::PhysicalSize::new(width, 4000));
        // The page's entrance fade runs frame by frame.
        for _ in 0..10 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            let _ = elements(&app, "ep_card")
                .iter()
                .map(|card| card.computed_opacity())
                .sum::<f32>();
        }
        let cards = elements(&app, "ep_card");
        assert_eq!(cards.len(), 4);
        // The watched disc stays mounted so it can fade in and out.
        let watched = elements(&app, "episode_watched")
            .iter()
            .filter(|disc| disc.computed_opacity() > 0.99)
            .count();
        assert_eq!(watched, 2);
        assert_eq!(elements(&app, "episode_progress").len(), 1);
        assert_eq!(elements(&app, "episode_runtime").len(), 2);
        assert_eq!(elements(&app, "episode_progress_track").len(), 1);
        let percentages: Vec<_> = elements(&app, "episode_percentage")
            .into_iter()
            .filter_map(|element| element.accessible_label())
            .collect();
        assert_eq!(percentages, ["45%"]);
        for name in ["episode_title", "episode_synopsis", "episode_content"] {
            for child in elements(&app, name) {
                let p = child.absolute_position();
                let size = child.size();
                assert!(
                    cards.iter().any(|card| {
                        let origin = card.absolute_position();
                        let bounds = card.size();
                        p.x >= origin.x - 0.5
                            && p.y >= origin.y + if tv { 62.0 } else { 45.0 }
                            && p.x + size.width <= origin.x + bounds.width + 0.5
                            && p.y + size.height <= origin.y + bounds.height - 10.0
                    }),
                    "{name} must fit below the badges at {width}px"
                );
            }
        }
    }
    app.global::<nova::InterfaceStyle>().set_tv(false);
    // Missing artwork and synopsis metadata retain the full card canvas.
    // Mix metadata availability to cover the wide grid's shared row layout.
    app.set_episode_rows(
        Rc::new(VecModel::from(vec![
            nova::EpisodeRow {
                text: "Episode 1".into(),
                ep_no: "S1 E1".into(),
                date: "Oct 4, 2026".into(),
                ..Default::default()
            },
            nova::EpisodeRow {
                text: "A Very Long Episode Title That Wraps Across Two Lines Without Artwork"
                    .into(),
                ep_no: "S1 E2".into(),
                date: "Oct 4, 2026".into(),
                runtime: "24m".into(),
                progress: 0.45,
                watched: true,
                ..Default::default()
            },
            nova::EpisodeRow {
                text: "An episode with artwork".into(),
                ep_no: "S1 E3".into(),
                has_thumb: true,
                thumb: slint::Image::from_rgba8(slint::SharedPixelBuffer::new(1, 1)),
                ..Default::default()
            },
            nova::EpisodeRow {
                text: "An episode with a synopsis".into(),
                ep_no: "S1 E4".into(),
                details: "Episode information remains readable even without artwork.".into(),
                ..Default::default()
            },
        ]))
        .into(),
    );
    for width in [320, 390, 620, 1280] {
        app.window().set_size(slint::PhysicalSize::new(width, 4000));
        // The page's entrance fade runs frame by frame.
        for _ in 0..10 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            let _ = elements(&app, "ep_card")
                .iter()
                .map(|card| card.computed_opacity())
                .sum::<f32>();
        }
        let cards = elements(&app, "ep_card");
        assert_eq!(cards.len(), 4);
        for card in &cards {
            assert!(
                card.size().height >= 240.0,
                "every episode keeps its full canvas at {width}px"
            );
            assert!(
                (card.size().height - cards[2].size().height).abs() < 0.5,
                "missing metadata must not change card height at {width}px"
            );
        }
        for child in elements(&app, "episode_content") {
            let p = child.absolute_position();
            let size = child.size();
            assert!(
                cards.iter().any(|card| {
                    let origin = card.absolute_position();
                    let bounds = card.size();
                    p.x >= origin.x - 0.5
                        && p.y >= origin.y + 52.0
                        && p.x + size.width <= origin.x + bounds.width + 0.5
                        && p.y + size.height <= origin.y + bounds.height - 10.0
                }),
                "episode content must clear badges and fit its card at {width}px"
            );
        }
    }
}

#[test]
fn long_date_and_runtime_labels_share_the_episode_footer() {
    if !crate::isolation::run(concat!(
        module_path!(),
        "::",
        "long_date_and_runtime_labels_share_the_episode_footer"
    )) {
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = nova::AppWindow::new().unwrap();
    use_cinema_cards(&app);
    app.global::<nova::Anim>().set_enabled(false);
    app.set_modal_visible(true);
    app.set_modal_episodes(true);
    app.set_detail_tab(3);
    app.set_selected_title("An unusually long series title for the episode picker".into());
    app.set_season_names(Rc::new(VecModel::from(vec!["Season 1".into()])).into());
    app.set_season_combo_idx(0);
    app.window().show().unwrap();
    for (language, date, runtime) in [
        (
            "en",
            "Wednesday, September 30, 2026",
            "1 hour and 24 minutes",
        ),
        ("hr", "srijeda, 30. rujna 2026.", "1 sat i 24 minute"),
    ] {
        slint::select_bundled_translation(language).unwrap();
        app.set_episode_rows(
            Rc::new(VecModel::from(vec![nova::EpisodeRow {
                text: "An episode with a long title that deliberately wraps over two lines".into(),
                ep_no: "S1 E12".into(),
                date: date.into(),
                runtime: runtime.into(),
                ..Default::default()
            }]))
            .into(),
        );
        for (width, height) in [
            (320, 2000),
            (360, 2000),
            (390, 2000),
            (780, 360),
            (1280, 1000),
        ] {
            app.window()
                .set_size(slint::PhysicalSize::new(width, height));
            // A renderer normally evaluates these bindings before timers run.
            // Query the geometry before each tick for the headless backend.
            for _ in 0..8 {
                let _ = elements(&app, "episode_content")
                    .iter()
                    .map(|e| e.size())
                    .collect::<Vec<_>>();
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            }
            // The short viewport can clip the card completely under the header;
            // its mounted geometry is covered at the same width above.
            let Some(content) = elements(&app, "episode_content").into_iter().next() else {
                assert!(height == 360, "episode footer must be visible at {width}px");
                continue;
            };
            let date = elements(&app, "episode_date").remove(0);
            let runtime = elements(&app, "episode_runtime").remove(0);
            let left = content.absolute_position().x;
            let right = left + content.size().width;
            for text in [&date, &runtime] {
                assert!(text.size().width > 0.0);
                assert!(text.absolute_position().x >= left - 0.5);
                assert!(
                    text.absolute_position().x + text.size().width <= right + 0.5,
                    "{language} {width}x{height}: metadata must fit inside the content column"
                );
            }
            assert!(
                // The " · " separator is part of the runtime text.
                date.absolute_position().x + date.size().width
                    <= runtime.absolute_position().x + 0.5,
                "{language} {width}x{height}: date and runtime must not overlap"
            );
        }
    }
    slint::select_bundled_translation("en").unwrap();
}
