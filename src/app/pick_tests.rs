use super::*;

fn title(type_: &str, id: &str, genres: &[&str], minutes: Option<u32>) -> Candidate {
    Candidate {
        key: (type_.into(), id.into()),
        name: id.into(),
        genres: genres.iter().map(|genre| (*genre).to_owned()).collect(),
        poster_url: String::new(),
        minutes,
        finished: false,
    }
}

fn session(titles: Vec<Candidate>) -> Session {
    Session {
        titles,
        ..Session::default()
    }
}

fn current(session: &Session) -> Option<&str> {
    session.current.as_ref().map(|(_, id)| id.as_str())
}

/// Whatever the random numbers are, every fitting title comes up once before
/// any comes back, and never twice in a row.
#[test]
fn no_title_repeats_until_all_were_shown() {
    for seed in 0..50u64 {
        let mut session = session(
            (0..7)
                .map(|i| title("movie", &format!("m{i}"), &[], None))
                .collect(),
        );
        let number = |i: u64| {
            (seed + 1)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(i as u32 * 7)
        };
        session.filter(Filters::default(), number(0));
        let mut round = vec![current(&session).unwrap().to_owned()];
        for i in 1..21 {
            let before = round.last().unwrap().clone();
            session.next(number(i));
            let now = current(&session).unwrap().to_owned();
            assert_ne!(now, before);
            round.push(now);
        }
        for shown in round.chunks(7) {
            assert_eq!(shown.iter().collect::<HashSet<_>>().len(), 7);
        }
    }
}

#[test]
fn a_single_fit_stays_and_no_fit_is_empty() {
    let mut session = session(vec![title("movie", "only", &["Drama"], Some(100))]);
    session.filter(Filters::default(), 5);
    session.next(9);
    assert_eq!(current(&session), Some("only"));
    session.filter(
        Filters {
            genre: "Comedy".into(),
            ..Filters::default()
        },
        5,
    );
    assert_eq!(current(&session), None);
    assert!(session.picked().is_none());
}

/// The chosen length itself fits, a title without a known one does not, and
/// only those the other filters would take are counted as missing.
#[test]
fn length_filter_includes_its_limit_and_counts_unknown_lengths() {
    let mut finished = title("movie", "seen", &["Drama"], None);
    finished.finished = true;
    let mut session = session(vec![
        title("movie", "short", &["Drama"], Some(90)),
        title("movie", "long", &["Drama"], Some(91)),
        title("movie", "unknown", &["Drama"], None),
        title("movie", "other", &["Comedy"], None),
        title("series", "show", &["Drama"], None),
        finished,
    ]);
    session.filter(
        Filters {
            media_type: SmartMediaType::Movies,
            longest: Some(90),
            genre: "Drama".into(),
            unfinished: true,
        },
        0,
    );
    assert_eq!(current(&session), Some("short"));
    assert_eq!(session.fitting().len(), 1);
    assert_eq!(session.unknown_length(), 1);
    // Without a length nothing is left out for lacking one.
    session.filter(
        Filters {
            unfinished: true,
            ..Filters::default()
        },
        0,
    );
    assert_eq!(session.fitting().len(), 5);
    assert_eq!(session.unknown_length(), 0);
    session.filter(Filters::default(), 0);
    assert_eq!(session.fitting().len(), 6, "finished titles on request");
}

#[test]
fn genres_are_listed_once_by_name() {
    let titles = [
        title("movie", "a", &["Drama", "comedy"], None),
        title("movie", "b", &["Comedy", " Action ", ""], None),
    ];
    assert_eq!(genres(&titles), ["Action", "comedy", "Drama"]);
}

/// Only allowed titles are read at all, finished ones are known by their
/// history or their status, and lengths come from cached metadata.
#[test]
fn candidates_respect_the_profile_and_know_finished_titles() {
    let entry = |id: &str| -> LibraryEntry {
        serde_json::from_value(serde_json::json!({
            "id": id, "type_": "movie", "name": id, "genres": ["Saved"],
        }))
        .unwrap()
    };
    let mut data = Shared {
        entries: vec![entry("open"), entry("seen"), entry("done"), entry("secret")],
        ..Shared::default()
    };
    data.entries[2].watch_status = WatchStatus::Completed;
    Bridge::set_episode_watched_locked(&mut data.progress, "seen", "seen", true);
    let header = |runtime: &str| -> MetaHeader {
        let mut header = MetaHeader::default();
        header.details.runtime = runtime.into();
        header
    };
    let found = candidates(
        &data,
        &Default::default(),
        |_, id| id != "secret",
        |_, id| {
            assert_ne!(id, "secret", "a hidden title is not even looked up");
            (Vec::new(), (id == "open").then(|| header("1 h 52 min")))
        },
    );
    let facts = found
        .iter()
        .map(|title| (title.name.as_str(), title.minutes, title.finished))
        .collect::<Vec<_>>();
    assert_eq!(
        facts,
        [
            ("open", Some(112), false),
            ("seen", None, true),
            ("done", None, true),
        ]
    );
    assert_eq!(found[0].genres, ["Saved"]);
}

/// The sheet itself: the toolbar button, a pick, another one, a filter that
/// leaves nothing, the remote's keys, and Open.
#[test]
fn the_sheet_picks_filters_and_opens_a_title() {
    use super::super::library_select::tests::{
        bridge, button, center, entry, isolated, press_key, run_until, step, tap_at,
    };
    use slint::platform::Key;
    let name = "pick::tests::the_sheet_picks_filters_and_opens_a_title";
    let Some(root) = isolated(name) else { return };
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_system_time();
    let app = AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    let bridge = bridge(&app, &root);
    let ui = app.global::<crate::LibraryBridge>();
    {
        let mut state = bridge.shared.lock().unwrap();
        state.entries = ["a", "b", "c"]
            .iter()
            .map(|id| entry("movie", id, &[]))
            .collect();
        state.entries[0].genres = vec!["Drama".into()];
        Bridge::set_episode_watched_locked(&mut state.progress, "c", "c", true);
    }
    app.window().set_size(slint::PhysicalSize::new(412, 915));
    app.set_show_home(false);
    app.set_show_library(true);
    app.show().unwrap();
    bridge.apply_library_to_ui();
    let ready = || {
        let weak = app.as_weak();
        run_until(move || {
            let app = weak.unwrap();
            let ui = app.global::<crate::LibraryBridge>();
            ui.get_pick_open() && !ui.get_pick_loading()
        });
    };
    run_until({
        let started = std::time::Instant::now();
        move || started.elapsed() > Duration::from_millis(300)
    });

    let pick = button(&app, "Pick for me");
    assert!(pick.size().width >= 44.0 && pick.size().height >= 44.0);
    tap_at(&app, center(&pick));
    ready();
    assert_eq!(ui.get_pick_count(), 2, "the finished movie is left out");
    let first = ui.get_pick_title();
    ui.invoke_pick_another();
    assert_ne!(ui.get_pick_title(), first);
    assert_eq!(ui.get_pick_facts(), "Movie");
    // Genre rows: any, then the library's own.
    assert_eq!(ui.get_pick_genres().row_count(), 2);
    ui.set_pick_genre(1);
    ui.invoke_pick_changed();
    assert_eq!(
        (ui.get_pick_title(), ui.get_pick_count()),
        ("Title a".into(), 1)
    );
    ui.set_pick_length(1);
    ui.invoke_pick_changed();
    assert!(!ui.get_pick_found());
    assert_eq!(ui.get_pick_unknown(), 1);

    // Keys stay in the sheet: Left on the length row takes the limit off.
    press_key(&app, Key::DownArrow);
    press_key(&app, Key::DownArrow);
    press_key(&app, Key::LeftArrow);
    assert_eq!(ui.get_pick_length(), 0);
    assert!(ui.get_pick_found());
    press_key(&app, Key::Escape);
    step(300);
    assert!(!ui.get_pick_open());
    assert!(app.get_show_library(), "Back only closed the sheet");

    // A new opening starts over, and Open leads to the title.
    ui.invoke_pick_start();
    ready();
    assert_eq!(ui.get_pick_genre(), 0);
    ui.set_pick_genre(1);
    ui.invoke_pick_changed();
    ui.invoke_pick_open_title();
    assert!(!ui.get_pick_open());
    assert_eq!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .id,
        "a"
    );
}
