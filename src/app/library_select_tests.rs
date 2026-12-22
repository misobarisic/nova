//! Select mode's rules on plain data, and the whole flow through the real
//! page, Bridge and storage.
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::platform::{Key, PointerEventButton, WindowEvent};

fn key(id: &str) -> TitleKey {
    ("series".into(), id.into())
}
fn keys(ids: &[&str]) -> Vec<TitleKey> {
    ids.iter().map(|id| key(id)).collect()
}
fn selected(selection: &Selection) -> Vec<String> {
    let mut ids = selection
        .keys
        .iter()
        .map(|(_, id)| id.clone())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

#[test]
fn ranges_start_at_the_last_picked_title_and_follow_the_shown_order() {
    let shown = keys(&["a", "b", "c", "d", "e"]);
    let mut selection = Selection::default();
    // Without a starting point only the clicked title is picked.
    selection.extend_to(&shown, key("d"));
    assert_eq!(selected(&selection), ["d"]);
    selection.extend_to(&shown, key("b"));
    assert_eq!(selected(&selection), ["b", "c", "d"]);
    // The same title in another category's order starts a new range.
    let other = keys(&["d", "x", "y"]);
    selection.extend_to(&other, key("x"));
    assert_eq!(selected(&selection), ["b", "c", "d", "x"]);
    selection.toggle(key("c"));
    assert_eq!(selected(&selection), ["b", "d", "x"]);
}

#[test]
fn hidden_titles_are_the_selected_ones_the_view_does_not_show() {
    let mut selection = Selection::default();
    for id in ["a", "b", "c"] {
        selection.toggle(key(id));
    }
    assert_eq!(selection.hidden(&keys(&["b", "z"])), 2);
    assert_eq!(selection.flags(&keys(&["b", "z"])), [true, false]);
    assert_eq!(selection.hidden(&keys(&["a", "b", "c"])), 0);
    // The same id as a movie is another title.
    assert_eq!(selection.hidden(&[("movie".into(), "a".into())]), 3);
}

#[test]
fn category_rows_go_from_some_to_all_to_none_and_keep_one_status() {
    let row = |name: &str, status, mark| CategoryDraft {
        name: name.into(),
        status,
        before: mark,
        now: mark,
    };
    let mut selection = Selection {
        categories: vec![
            row("Weekend", false, CategoryMark::Some),
            row("Waiting", true, CategoryMark::Some),
            row("Paused", true, CategoryMark::All),
        ],
        ..Selection::default()
    };
    let marks = |selection: &Selection| {
        selection
            .categories
            .iter()
            .map(|row| row.now)
            .collect::<Vec<_>>()
    };
    selection.toggle_category("Weekend");
    selection.toggle_category("Waiting");
    assert_eq!(
        marks(&selection),
        [CategoryMark::All, CategoryMark::All, CategoryMark::None]
    );
    selection.toggle_category("Weekend");
    assert_eq!(marks(&selection)[0], CategoryMark::None);
}

/// Run the named test (its path below `app`) in a process of its own with
/// fresh storage.
pub(in crate::app) fn isolated(test: &str) -> Option<PathBuf> {
    const ROOT: &str = "NOVA_LIBRARY_SELECT_TEST_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        return Some(root.into());
    }
    let root = std::env::temp_dir().join(format!(
        "nova-{}-{}-{}",
        test.replace("::", "-"),
        std::process::id(),
        nova_config::now_ms()
    ));
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env(ROOT, &root)
        .env("XDG_CACHE_HOME", root.join("cache"))
        .args(["--exact", &format!("app::{test}"), "--nocapture"])
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(root);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    None
}

pub(in crate::app) fn bridge(app: &AppWindow, root: &Path) -> Bridge {
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        crate::player::Player::setup(app),
        DownloadCoordinator::new(root.join("downloads")),
    );
    super::super::run::wire_page_navigation(app, &bridge);
    setup_library_selection(app, &bridge);
    super::super::pick::setup_pick(app, &bridge);
    let b = bridge.clone();
    app.on_undo_pressed(move |serial| b.undo_pressed(serial));
    let b = bridge.clone();
    app.on_undo_expired(move |serial| b.undo_expired(serial));
    bridge
}

pub(in crate::app) fn entry(type_: &str, id: &str, categories: &[&str]) -> LibraryEntry {
    serde_json::from_value(serde_json::json!({
        "id": id, "type_": type_, "name": format!("Title {id}"), "categories": categories,
    }))
    .unwrap()
}

fn index(app: &AppWindow, id: &str) -> i32 {
    app.get_library()
        .iter()
        .position(|card| card.id == id)
        .unwrap_or_else(|| panic!("{id} is not shown")) as i32
}

/// Run the real event loop until `done`, for work that visits a worker.
pub(in crate::app) fn run_until(done: impl Fn() -> bool + 'static) {
    let started = std::time::Instant::now();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(3),
        move || {
            assert!(started.elapsed() < Duration::from_secs(20), "timed out");
            if done() {
                slint::quit_event_loop().unwrap();
            }
        },
    );
    slint::run_event_loop().unwrap();
}

/// Fifty titles: each change is one library or progress save that records
/// every title for sync, and one undo takes all of it back.
#[test]
fn fifty_titles_change_with_one_save_and_undo_as_one() {
    let name = "library_select::tests::fifty_titles_change_with_one_save_and_undo_as_one";
    let Some(root) = isolated(name) else { return };
    storage::init_at(&root);
    profiles::initialize().unwrap();
    i_slint_backend_testing::init_integration_test_with_system_time();
    let app = AppWindow::new().unwrap();
    let bridge = bridge(&app, &root);
    let writer = persistence::start().unwrap();
    let ui = app.global::<crate::LibraryBridge>();
    let entries = || bridge.shared.lock().unwrap().entries.clone();
    {
        let mut state = bridge.shared.lock().unwrap();
        state.cache_settings.categories = vec!["Weekend".into(), "Kids".into()];
        state.entries = (0..50)
            .map(|i| entry("movie", &format!("tt{i:02}"), &["Kids"]))
            .chain([entry("movie", "tt99", &[])])
            .collect();
    }
    bridge.persist_library();
    persistence::flush().unwrap();
    bridge.apply_library_to_ui();
    let weak = app.as_weak();
    run_until(move || weak.unwrap().get_library().row_count() == 51);
    let before = entries();
    let select = || {
        for i in 0..50 {
            ui.invoke_select_toggle(index(&app, &format!("tt{i:02}")));
        }
        assert_eq!(ui.get_selected_count(), 50);
    };
    // Library snapshots differ from the previous save only through the diff
    // that also feeds sync, so the stored library proves what was recorded.
    let saved = || {
        persistence::flush().unwrap();
        let mut entries = read_persisted_library();
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        entries
    };
    let saves = persistence::admission_revision;

    // Status.
    select();
    let at = saves();
    ui.invoke_selection_status(7);
    assert_eq!(saves() - at, 1, "one save for fifty titles");
    assert!(!ui.get_selecting(), "the action ends select mode");
    assert_eq!(app.get_undo_message(), "50 titles set to Completed");
    assert_eq!(
        saved()
            .iter()
            .filter(|e| e.watch_status == WatchStatus::Completed)
            .count(),
        50
    );
    let at = saves();
    app.invoke_undo_pressed(app.get_undo_serial());
    assert_eq!(saves() - at, 1, "undo is one save as well");
    assert!(entries() == before);

    // Categories: one added, one taken off.
    select();
    ui.invoke_selection_categories_open();
    assert_eq!(
        ui.get_selection_category_flags().iter().collect::<Vec<_>>(),
        [false, true]
    );
    ui.invoke_selection_category_toggled("Weekend".into());
    ui.invoke_selection_category_toggled("Kids".into());
    assert!(entries() == before, "nothing is saved before Apply");
    let at = saves();
    ui.invoke_selection_categories_apply();
    assert_eq!(saves() - at, 1);
    assert_eq!(app.get_undo_message(), "Categories changed for 50 titles");
    assert_eq!(
        saved()
            .iter()
            .filter(|e| e.categories == ["Weekend"])
            .count(),
        50
    );
    app.invoke_undo_pressed(app.get_undo_serial());
    assert!(entries() == before);

    // Remove, with the former order back after undo.
    select();
    let at = saves();
    ui.invoke_selection_remove();
    assert_eq!(saves() - at, 1);
    assert_eq!(app.get_undo_message(), "50 titles removed");
    assert_eq!(saved().len(), 1);
    app.invoke_undo_pressed(app.get_undo_serial());
    assert!(entries() == before);

    // An undo leaves alone what changed again since, as from another device.
    select();
    ui.invoke_selection_status(2);
    bridge.shared.lock().unwrap().entries[0].watch_status = WatchStatus::Watching;
    app.invoke_undo_pressed(app.get_undo_serial());
    assert_eq!(entries()[0].watch_status, WatchStatus::Watching);
    assert!(entries()[1..] == before[1..]);
    drop(writer);
}

/// Watched: movies and series with an episode list are marked together, the
/// rest is counted and named in the notice.
#[test]
fn watched_reports_the_series_without_an_episode_list() {
    let name = "library_select::tests::watched_reports_the_series_without_an_episode_list";
    let Some(root) = isolated(name) else { return };
    storage::init_at(&root);
    profiles::initialize().unwrap();
    i_slint_backend_testing::init_integration_test_with_system_time();
    let app = AppWindow::new().unwrap();
    let bridge = bridge(&app, &root);
    let writer = persistence::start().unwrap();
    let ui = app.global::<crate::LibraryBridge>();
    let video = |id: &str, released: &str| -> Video {
        serde_json::from_value(serde_json::json!({
            "id": id, "season": 1, "episode": 1, "released": released,
        }))
        .unwrap()
    };
    write_episodes_cache_for(
        "series",
        "tt1",
        &[
            video("tt1:1:1", "2001-01-01"),
            video("tt1:1:2", "2999-01-01"),
        ],
    );
    write_episodes_cache_for("series", "tt4", &[video("tt4:1:1", "2999-01-01")]);
    {
        let mut state = bridge.shared.lock().unwrap();
        state.entries = vec![
            entry("series", "tt1", &[]),
            entry("movie", "tt2", &[]),
            entry("series", "tt3", &[]),
            entry("series", "tt4", &[]),
        ];
        // Half way through the movie: undo gives the position back.
        Bridge::set_episode_watched_locked(&mut state.progress, "tt2", "tt2", false);
        state
            .progress
            .get_mut(&progress_map_key("tt2", "tt2"))
            .unwrap()
            .position_secs = 321.0;
    }
    bridge.persist_library();
    persistence::flush().unwrap();
    bridge.apply_library_to_ui();
    // A save landing during the read empties the page until its next refresh.
    let weak = app.as_weak();
    run_until(move || weak.unwrap().get_library().row_count() == 4);
    for id in ["tt1", "tt2", "tt3", "tt4"] {
        ui.invoke_select_toggle(index(&app, id));
    }
    ui.invoke_selection_watched();
    let weak = app.as_weak();
    run_until(move || weak.unwrap().get_undo_visible());

    let watched = |series: &str, episode: &str| {
        bridge
            .shared
            .lock()
            .unwrap()
            .progress
            .get(&progress_map_key(series, episode))
            .is_some_and(|progress| progress.watched)
    };
    assert_eq!(app.get_undo_message(), "2 titles marked watched");
    assert!(watched("tt1", "tt1:1:1") && watched("tt2", "tt2"));
    assert!(
        !watched("tt1", "tt1:1:2"),
        "unaired episodes stay as they are"
    );
    assert_eq!(
        app.get_library_notice(),
        "1 series could not be marked, because Nova has no episode list for it yet. Open it once, then try again. 1 series has no released episodes yet."
    );
    assert!(!ui.get_selecting());

    app.invoke_undo_pressed(app.get_undo_serial());
    assert!(!watched("tt1", "tt1:1:1") && !watched("tt2", "tt2"));
    assert_eq!(
        bridge.shared.lock().unwrap().progress[&progress_map_key("tt2", "tt2")].position_secs,
        321.0
    );
    persistence::flush().unwrap();
    drop(writer);
}

/// Frame by frame: a press reaches a card through two nested hold delays.
pub(in crate::app) fn step(ms: u64) {
    for _ in 0..ms.div_ceil(16) {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    }
}

pub(in crate::app) fn button(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|item| item.accessible_role() == Some(AccessibleRole::Button))
        .unwrap_or_else(|| panic!("no button {label}"))
}

pub(in crate::app) fn center(element: &ElementHandle) -> slint::LogicalPosition {
    let (at, size) = (element.absolute_position(), element.size());
    slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0)
}

fn press(app: &AppWindow, at: slint::LogicalPosition) {
    app.window()
        .dispatch_event(WindowEvent::PointerMoved { position: at });
    app.window().dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
}

fn release(app: &AppWindow, at: slint::LogicalPosition) {
    app.window().dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
    app.window().dispatch_event(WindowEvent::PointerExited);
}

pub(in crate::app) fn tap_at(app: &AppWindow, at: slint::LogicalPosition) {
    press(app, at);
    step(150);
    release(app, at);
    step(300);
}

/// The middle of a title's poster.
fn poster(app: &AppWindow, id: &str) -> slint::LogicalPosition {
    let title = format!("Title {id}");
    let caption = ElementQuery::from_root(app)
        .match_type_name("Text")
        .find_all()
        .into_iter()
        .find(|text| text.accessible_label().as_deref() == Some(title.as_str()))
        .unwrap_or_else(|| panic!("{title} is not drawn"));
    let at = caption.absolute_position();
    slint::LogicalPosition::new(at.x + 60.0, at.y - 90.0)
}

pub(in crate::app) fn press_key(app: &AppWindow, key: impl Into<SharedString>) {
    let text: SharedString = key.into();
    app.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    step(50);
}

/// The page itself: hold, Select, tap, a drag over the posters, the bar and
/// Back on a phone; Ctrl, Shift and the keyboard on a desktop; the remote.
#[test]
fn select_mode_works_by_touch_mouse_keyboard_and_remote() {
    let name = "library_select::tests::select_mode_works_by_touch_mouse_keyboard_and_remote";
    let Some(root) = isolated(name) else { return };
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = AppWindow::new().unwrap();
    app.set_animations(false);
    app.set_anim_transitions(false);
    let bridge = bridge(&app, &root);
    let ui = app.global::<crate::LibraryBridge>();
    bridge.shared.lock().unwrap().entries = ["a", "b", "c", "d", "e", "f"]
        .iter()
        .map(|id| entry("series", id, &[]))
        .collect();
    bridge.apply_category_rows();
    let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = picked.clone();
    app.on_library_filter_picked(move |name| log.borrow_mut().push(name.to_string()));
    let opened = Rc::new(std::cell::Cell::new(0));
    let count = opened.clone();
    app.on_library_item_picked(move |_| count.set(count.get() + 1));
    let homes = Rc::new(std::cell::Cell::new(0));
    let count = homes.clone();
    app.on_home_picked(move || count.set(count.get() + 1));

    app.set_touch_menus(true);
    app.window().set_size(slint::PhysicalSize::new(412, 915));
    app.set_show_home(false);
    app.set_show_library(true);
    app.show().unwrap();
    app.set_library_sort(1);
    bridge.apply_library_to_ui();
    step(400);

    // Hold, then the menu's first row.
    let a = poster(&app, "a");
    press(&app, a);
    step(800);
    release(&app, a);
    step(400);
    let select = button(&app, "Select");
    assert!(select.size().height >= 44.0);
    tap_at(&app, center(&select));
    assert!(ui.get_selecting());
    assert_eq!(ui.get_selected_count(), 1);
    // A tap picks instead of opening, and picks off again.
    tap_at(&app, poster(&app, "b"));
    assert_eq!(ui.get_selected_count(), 2);
    tap_at(&app, poster(&app, "b"));
    assert_eq!(ui.get_selected_count(), 1);
    assert_eq!(opened.get(), 0);

    // A sideways drag that starts on a poster changes nothing.
    let drag = |from: slint::LogicalPosition| {
        press(&app, from);
        for i in 1..=8 {
            step(16);
            app.window().dispatch_event(WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(from.x - 30.0 * i as f32, from.y),
            });
        }
        release(&app, slint::LogicalPosition::new(from.x - 240.0, from.y));
        step(600);
    };
    let from = poster(&app, "b");
    drag(slint::LogicalPosition::new(from.x + 60.0, from.y));
    assert!(picked.borrow().is_empty(), "no category change");
    assert_eq!(ui.get_selected_count(), 1);

    // Select all, the status sheet, and one undo for everything.
    tap_at(&app, center(&button(&app, "Select all")));
    assert_eq!(ui.get_selected_count(), 6);
    assert!(!ui.get_can_select_all());
    tap_at(&app, center(&button(&app, "Status")));
    assert!(ui.get_card_menu_open());
    app.set_system_back_request(app.get_system_back_request() + 1);
    step(400);
    assert!(ui.get_selecting(), "Back closes the sheet first");
    tap_at(&app, center(&button(&app, "Remove")));
    assert_eq!(bridge.shared.lock().unwrap().entries.len(), 0);
    assert!(!ui.get_selecting());
    tap_at(&app, center(&button(&app, "Undo")));
    assert_eq!(bridge.shared.lock().unwrap().entries.len(), 6);

    // Back leaves select mode, and only then the page. Outside select mode
    // the same drag changes the category again.
    ui.invoke_select_toggle(0);
    step(50);
    app.set_system_back_request(app.get_system_back_request() + 1);
    step(50);
    assert!(!ui.get_selecting());
    assert_eq!(homes.get(), 0);
    let from = poster(&app, "b");
    drag(slint::LogicalPosition::new(from.x + 60.0, from.y));
    assert_eq!(picked.borrow().len(), 1);

    // Desktop: Ctrl+click starts, Shift+click takes the range.
    app.set_touch_menus(false);
    app.window().set_size(slint::PhysicalSize::new(1440, 900));
    step(600);
    let with = |key: Key, id: &str| {
        app.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        tap_at(&app, poster(&app, id));
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    };
    with(Key::Control, "b");
    with(Key::Shift, "e");
    assert_eq!(ui.get_selected_count(), 4);
    assert_eq!(opened.get(), 0);
    press_key(&app, Key::Escape);
    assert!(!ui.get_selecting());

    // Keyboard: Space picks, Down past the last row reaches the bar, whose
    // Watched action has nothing to mark for series without episodes.
    app.set_library_kb_zone(2);
    app.set_library_kb_idx(0);
    press_key(&app, " ");
    press_key(&app, Key::RightArrow);
    press_key(&app, Key::Return);
    assert_eq!(ui.get_selected_count(), 2);
    press_key(&app, Key::DownArrow);
    press_key(&app, Key::RightArrow);
    press_key(&app, Key::RightArrow);
    press_key(&app, Key::Return);
    assert!(ui.get_card_menu_open(), "the category sheet is open");
    press_key(&app, Key::Escape);
    assert!(!ui.get_card_menu_open());
    assert!(ui.get_selecting());
    // The status sheet hands the keys back to the page as well.
    press_key(&app, Key::LeftArrow);
    press_key(&app, Key::LeftArrow);
    press_key(&app, Key::Return);
    step(400);
    assert!(ui.get_card_menu_open());
    press_key(&app, Key::Escape);
    step(400);
    assert!(!ui.get_card_menu_open());
    assert!(ui.get_selecting());
    press_key(&app, Key::Escape);
    assert!(!ui.get_selecting());

    // Remote: the hold menu starts with Select, OK picks, Back leaves.
    app.global::<crate::InterfaceStyle>().set_tv(true);
    step(300);
    app.set_library_kb_zone(2);
    app.set_library_kb_idx(0);
    press_key(&app, Key::Menu);
    step(400);
    // The sheet starts on Cancel, its last row.
    for _ in 0..6 {
        press_key(&app, Key::UpArrow);
    }
    press_key(&app, Key::Return);
    step(400);
    assert_eq!(ui.get_selected_count(), 1);
    press_key(&app, Key::RightArrow);
    press_key(&app, Key::Return);
    assert_eq!(ui.get_selected_count(), 2);
    press_key(&app, Key::Back);
    assert!(!ui.get_selecting());
}
