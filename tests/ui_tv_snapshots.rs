//! Opt-in TV-mode screenshots for design review (not an assertion suite).
//!
//! Renders Home, Detail, the stream list (local and "Play on"), Player,
//! Search, Settings, Calendar, Downloads, Library, Discover, Onboarding and
//! Profiles in TV interface mode at 1920x1080
//! (or `NOVA_TV_SNAP_SIZE`, e.g. `1280x720`) with the testing backend's
//! built-in software renderer and writes PNGs to
//! `NOVA_TV_SNAP_DIR` (default `/tmp/claude-1000/nova-tv`), each file name
//! prefixed with `NOVA_TV_SNAP_TAG` (default `after`). Run with:
//!
//! `cargo test --test ui_tv_snapshots -- --ignored --nocapture`
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::rc::Rc;
use std::time::Duration;

fn s(text: &str) -> SharedString {
    SharedString::from(text)
}

fn settle(ms: u64) {
    for _ in 0..(ms / 16).max(1) {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
        slint::platform::update_timers_and_animations();
    }
}

/// A procedural "artwork": a two-colour diagonal gradient with soft bands,
/// enough structure to judge scrims, outlines and text contrast.
fn art(width: u32, height: u32, a: [u8; 3], b: [u8; 3]) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let w = width as f32;
    let h = height as f32;
    for (i, px) in buffer.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % width) as f32 / w;
        let y = (i as u32 / width) as f32 / h;
        let t =
            ((x * 0.7 + y * 0.3) + 0.08 * ((x * 18.0).sin() + (y * 11.0).cos())).clamp(0.0, 1.0);
        let glow = (1.0 - ((x - 0.7).powi(2) + (y - 0.35).powi(2)).sqrt() * 2.2).max(0.0);
        let mix = |c0: u8, c1: u8| {
            ((c0 as f32 * (1.0 - t) + c1 as f32 * t) + glow * 90.0).clamp(0.0, 255.0) as u8
        };
        *px = Rgba8Pixel {
            r: mix(a[0], b[0]),
            g: mix(a[1], b[1]),
            b: mix(a[2], b[2]),
            a: 255,
        };
    }
    Image::from_rgba8(buffer)
}

const PALETTE: [([u8; 3], [u8; 3]); 6] = [
    ([200, 90, 40], [40, 20, 60]),
    ([30, 110, 160], [10, 20, 30]),
    ([230, 200, 120], [90, 40, 20]),
    ([60, 150, 90], [10, 40, 50]),
    ([240, 240, 240], [120, 130, 160]),
    ([170, 40, 70], [30, 10, 20]),
];

fn poster(i: usize) -> Image {
    let (a, b) = PALETTE[i % PALETTE.len()];
    art(200, 300, a, b)
}

fn save(app: &nova::AppWindow, name: &str) {
    let dir =
        std::env::var("NOVA_TV_SNAP_DIR").unwrap_or_else(|_| "/tmp/claude-1000/nova-tv".into());
    let tag = std::env::var("NOVA_TV_SNAP_TAG").unwrap_or_else(|_| "after".into());
    std::fs::create_dir_all(&dir).unwrap();
    app.window().request_redraw();
    let shot = app.window().take_snapshot().expect("software snapshot");
    let (w, _) = snap_size();
    let path = format!("{dir}/{tag}-{w}-{name}.png");
    image::save_buffer(
        &path,
        shot.as_bytes(),
        shot.width(),
        shot.height(),
        image::ExtendedColorType::Rgba8,
    )
    .unwrap();
    println!("wrote {path}");
}

fn key(app: &nova::AppWindow, text: &str) {
    let text = SharedString::from(text);
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    settle(120);
}

fn down(app: &nova::AppWindow) {
    key(app, &SharedString::from(slint::platform::Key::DownArrow));
}

fn right(app: &nova::AppWindow) {
    key(app, &SharedString::from(slint::platform::Key::RightArrow));
}

fn new_app() -> nova::AppWindow {
    let app = nova::AppWindow::new().unwrap();
    nova_ui::initialize_fonts(app.window());
    app.global::<nova::InterfaceStyle>().set_tv(true);
    // Nova's real palette (Cinema surfaces, default violet accent).
    nova_ui::apply_theme(&app, false);
    let (w, h) = snap_size();
    app.window().set_size(slint::PhysicalSize::new(w, h));
    app
}

/// `NOVA_TV_SNAP_SIZE` as `WIDTHxHEIGHT` (default 1920x1080).
fn snap_size() -> (u32, u32) {
    std::env::var("NOVA_TV_SNAP_SIZE")
        .ok()
        .and_then(|size| {
            let (w, h) = size.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1920, 1080))
}

fn populate_home(app: &nova::AppWindow) {
    // Stand in for the backend's TvHero resolver (src/app/tv_hero.rs).
    let weak = app.as_weak();
    app.global::<nova::TvHero>().on_focused(move |kind, index| {
        let Some(app) = weak.upgrade() else { return };
        use slint::Model;
        let (key, title) = match kind {
            1 => {
                let row = app.get_home_continue().row_data(index as usize).unwrap();
                (
                    format!("{}/{}", row.media_type, row.id),
                    row.title.to_string(),
                )
            }
            3 => {
                let card = app
                    .get_home_catalog_cards()
                    .row_data(index as usize)
                    .unwrap();
                (
                    format!("{}/{}", card.media_type, card.id),
                    card.title.to_string(),
                )
            }
            _ => return,
        };
        publish_hero(&app, &key, &title, index as usize);
    });
    app.set_show_home(true);
    app.set_home_view(0);
    let titles = [
        "The Long Night",
        "Harbor Lights",
        "Ashfall",
        "Tidewater",
        "Northern Line",
        "Paper Moons",
        "Glass City",
        "Quiet Hours",
    ];
    let cont: Vec<nova::ContinueRow> = (0..8)
        .map(|i| nova::ContinueRow {
            id: s(&format!("tt{i}")),
            media_type: s("series"),
            episode_id: s(&format!("tt{i}:1:{}", i + 2)),
            title: s(titles[i]),
            subtitle: s("S1 E3 · The Crossing"),
            episode_title: s("The Crossing"),
            ep_no: s("S1 E3"),
            remaining: s("24 min left"),
            art_url: s(&format!("art{i}")),
            poster: art(320, 180, PALETTE[i % 6].0, PALETTE[i % 6].1),
            is_loaded: true,
            progress: 0.15 + 0.1 * i as f32,
            ..Default::default()
        })
        .collect();
    app.set_home_continue(Rc::new(VecModel::from(cont)).into());
    let sections = vec![
        nova::HomeCatalogSection {
            title: s("Popular movies"),
            first_card: 0,
            card_count: 12,
            ..Default::default()
        },
        nova::HomeCatalogSection {
            title: s("Top series"),
            first_card: 12,
            card_count: 12,
            ..Default::default()
        },
    ];
    let names = [
        "Dune Sea",
        "Cold Harbor",
        "Lanterns",
        "The Orchard",
        "Iron Bell",
        "Saltmarsh",
        "Night Train",
        "Afterglow",
        "Red Valley",
        "Ember",
        "Sundown",
        "Riverbend",
    ];
    let cards: Vec<nova::HomeCatalogCard> = (0..24)
        .map(|i| nova::HomeCatalogCard {
            section_index: (i / 12) as i32,
            flat_index: i as i32,
            id: s(&format!("c{i}")),
            media_type: s(if i < 12 { "movie" } else { "series" }),
            title: s(names[i % 12]),
            year: s("2024"),
            poster_url: s(&format!("p{i}")),
            poster: poster(i),
            is_loaded: true,
            ..Default::default()
        })
        .collect();
    app.set_home_catalog_sections(Rc::new(VecModel::from(sections)).into());
    app.set_home_catalog_cards(Rc::new(VecModel::from(cards)).into());
    app.set_home_catalog_order(Rc::new(VecModel::from(vec![-1, 0, 1])).into());
    app.set_home_catalog_positions(Rc::new(VecModel::from(vec![0, 3, 1, 2])).into());
    app.set_home_featured_title(s("The Long Night"));
    app.set_home_featured_type(s("series"));
    app.set_home_featured_rating(s("84"));
    app.set_home_featured_runtime(s("52 min"));
    app.set_home_featured_release_info(s("2019–2023"));
    app.set_home_featured_description(s("When the sun fails to rise over a remote fishing town, a reluctant harbour master and a stranded meteorologist must keep the lights on through a winter that will not end."));
    app.set_home_featured_backdrop(art(1280, 720, [210, 120, 60], [20, 30, 70]));
    app.set_home_featured_count(5);
    app.set_home_featured_index(0);
}

fn populate_detail(app: &nova::AppWindow) {
    app.set_show_home(false);
    app.set_modal_visible(true);
    app.set_in_library(true);
    app.set_detail_is_movie(false);
    app.set_detail_tab(0);
    app.set_selected_title(s("Harbor Lights"));
    app.set_selected_year(s("2021–2024"));
    app.set_selected_description(s("A coast-guard dispatcher in a storm-battered port town starts receiving distress calls from ships that sank decades ago, and the town's oldest families would rather she stopped listening."));
    app.set_selected_genre_list(
        Rc::new(VecModel::from(vec![
            s("Drama"),
            s("Mystery"),
            s("Thriller"),
        ]))
        .into(),
    );
    app.set_selected_backdrop(art(1280, 720, [30, 110, 160], [10, 15, 25]));
    app.set_selected_poster(poster(1));
    app.set_detail_watch_label(s("Resume S1 E3"));
    app.set_season_names(
        Rc::new(VecModel::from(vec![
            s("Season 1"),
            s("Season 2"),
            s("Season 3"),
        ]))
        .into(),
    );
    app.set_season_combo_idx(0);
    let episodes: Vec<nova::EpisodeRow> = (0..8)
        .map(|i| nova::EpisodeRow {
            id: s(&format!("e{i}")),
            text: s(&format!("{}. Episode title number {}", i + 1, i + 1)),
            details: s("The dispatcher hears a voice she recognises, and the harbour master refuses to answer."),
            lines: 3,
            thumb: art(320, 180, PALETTE[(i + 2) % 6].0, PALETTE[(i + 2) % 6].1),
            has_thumb: true,
            watched: i < 2,
            progress: if i < 2 { 1.0 } else if i == 2 { 0.4 } else { 0.0 },
            ep_no: s(&format!("EP {}", i + 1)),
            date: s("12 Mar 2021"),
            runtime: s("48 min"),
            ..Default::default()
        })
        .collect();
    app.set_episode_total(episodes.len() as i32);
    app.set_episode_rows(Rc::new(VecModel::from(episodes)).into());
    app.set_modal_episodes(true);
}

fn populate_streams(app: &nova::AppWindow) {
    populate_detail(app);
    app.set_stream_selector_open(true);
    app.set_stream_episode_number(s("S1 E3"));
    app.set_stream_episode_title(s("The Crossing"));
    app.set_stream_addons(
        Rc::new(VecModel::from(vec![
            s("Torrentio"),
            s("Debrid Search"),
            s("Local Files"),
        ]))
        .into(),
    );
    let rows: Vec<nova::StreamRow> = (0..6)
        .map(|i| nova::StreamRow {
            id: s(&format!("st{i}")),
            text: s("Torrentio 2160p"),
            title: s(&if i == 2 {
                "Harbor.Lights.2021.S01E03.The.Lantern.Keeper.1080p.AMZN.WEB-DL.DDP5.1.Atmos.H.264-FLUX.MULTi.Proper.Repack.Extended.Directors.Cut".to_string()
            } else {
                format!(
                    "Harbor.Lights.S01E03.{}.WEB-DL.DDP5.1.HDR.x265",
                    ["2160p", "1080p", "1080p", "720p", "2160p", "480p"][i]
                )
            }),
            metadata: s([
                "Torrentio · 4K HDR",
                "Torrentio · 1080p",
                "Debrid Search · 1080p",
                "Torrentio · 720p",
                "Local Files · 4K",
                "Torrentio · SD",
            ][i]),
            description: s("English · Dolby Digital Plus 5.1 · HEVC"),
            size: s(["14.2 GB", "4.1 GB", "3.8 GB", "1.2 GB", "15.0 GB", "420 MB"][i]),
            // Cinema row fields; row 2 is the long multi-line addon text.
            quality: s(["4K", "1080p", "1080p", "720p", "4K", "SD"][i]),
            meta: s(if i == 2 {
                "👤 1234 💾 14.2 GB ⚙️ Torrentio\n🇬🇧 🇩🇪 🇫🇷 🇭🇷 Multi audio · DDP5.1 · HDR10 · Dolby Vision"
            } else {
                ["14.2 GB · 312 seeders · HDR", "4.1 GB · 210 seeders", "", "1.2 GB · 88 seeders", "15.0 GB · Local", "420 MB · 12 seeders"][i]
            }),
            addon: s(["Torrentio", "Torrentio", "Debrid Search", "Torrentio", "Local Files", "Torrentio"][i]),
            details: s(if i == 2 { "👤 312 · ⚙ Torrentio" } else { "" }),
            lines: 3,
            last_used: i == 1,
            recommended: i == 0,
            ..Default::default()
        })
        .collect();
    app.set_stream_total(rows.len() as i32);
    app.set_streams(Rc::new(VecModel::from(rows)).into());
}

/// Inserts zero-width breaks after separators, as
/// `streams::breakable_release_title` does.
fn breakable(title: &str) -> String {
    title
        .chars()
        .flat_map(|c| {
            let brk = matches!(c, '.' | '_' | '-' | '/' | ']' | ')');
            std::iter::once(c).chain(brk.then_some('\u{200B}'))
        })
        .collect()
}

/// The stream selector with a remote output picked ("Play on"): rows are the
/// receiver's offers, built as `src/app/remote_playback.rs` does (metadata =
/// the addon's name lines, text = its description, plus the Cinema facts).
fn populate_remote_streams(app: &nova::AppWindow) {
    populate_streams(app);
    app.set_remote_devices(
        Rc::new(VecModel::from(vec![nova::RemoteDeviceRow {
            id: s("living-room"),
            name: s("Living room TV"),
            status: s("Ready"),
            ready: true,
            ..Default::default()
        }]))
        .into(),
    );
    app.set_remote_has_ready_devices(true);
    app.set_remote_target_id(s("living-room"));
    app.set_remote_target_name(s("Living room TV"));
    app.set_stream_addons(Rc::new(VecModel::from(vec![s("Torrentio"), s("Comet")])).into());
    app.set_stream_loading(Rc::new(VecModel::from(Vec::<bool>::new())).into());
    // (name, release title, description remainder, size, quality, addon, meta, extra)
    let offers = [
        (
            "Torrentio\n4k DV | HDR",
            "Harbor.Lights.S01E03.The.Crossing.2160p.WEB-DL.DV.HDR.DDP5.1.H.265",
            "👤 1204 💾 14.2 GB ⚙️ ThePirateBay\n🇬🇧 / 🇭🇷 · Multi Subs",
            "14.2 GB",
            "4K",
            "Torrentio",
            "14.2 GB · 1204 seeders · Dolby Vision · HDR10",
            "⚙️ ThePirateBay\n🇬🇧 / 🇭🇷 · Multi Subs",
        ),
        (
            "Torrentio\n1080p",
            "Harbor.Lights.S01E03.1080p.WEB-DL.DDP5.1.H.264",
            "👤 842 💾 3.1 GB ⚙️ 1337x",
            "3.1 GB",
            "1080p",
            "Torrentio",
            "3.1 GB · 842 seeders · 5.1 · H.264",
            "⚙️ 1337x",
        ),
        (
            "Comet\n[RD+] 1080p",
            "Harbor Lights 1x03 1080p HEVC",
            "💾 1.4 GB 🔎 Cached\n🇬🇧 English · Dual audio",
            "1.4 GB",
            "1080p",
            "Comet",
            "1.4 GB · Cached · HEVC · AAC 2.0",
            "🇬🇧 English · Dual audio",
        ),
        (
            "Comet\n[RD+] 720p",
            "Harbor.Lights.S01E03.720p.WEB.x264",
            "💾 860 MB 🔎 Cached",
            "860 MB",
            "720p",
            "Comet",
            "860 MB · Cached · AAC 2.0",
            "",
        ),
    ];
    let rows: Vec<nova::StreamRow> = offers
        .iter()
        .enumerate()
        .map(
            |(i, (name, title, description, size, quality, addon, meta, extra))| nova::StreamRow {
                id: s(&format!("offer{i}")),
                last_used: i == 1,
                recommended: i == 0,
                metadata: s(name),
                text: s(&format!("{title}\n{description}")),
                title: s(&breakable(title)),
                description: s(description),
                size: s(size),
                lines: 3,
                quality: s(quality),
                addon: s(addon),
                meta: s(meta),
                extra: s(extra),
                ..Default::default()
            },
        )
        .collect();
    app.set_stream_total(rows.len() as i32);
    app.set_stream_page_count(1);
    app.set_streams(Rc::new(VecModel::from(rows)).into());
}

/// Calendar: `view` 0 = month, 1 = week, 2 = agenda (timeline).
fn populate_calendar(app: &nova::AppWindow, view: i32) {
    app.set_show_home(false);
    app.set_show_library(false);
    app.set_show_settings(false);
    app.set_show_downloads(false);
    app.set_show_calendar(true);
    app.set_calendar_view(view);
    app.set_calendar_title(s(match view {
        0 => "October 2026",
        1 => "Oct 12–18, 2026",
        _ => "Oct 13–Nov 12, 2026",
    }));
    app.set_calendar_day_title(s("October 13, 2026"));
    app.set_calendar_count(9);
    let leads = [
        "Harbor Lights",
        "Paper Moons",
        "Northbound",
        "Glass Garden",
        "Signal Fires",
        "Night Ferry",
    ];
    // 42 cells from Mon Sep 28; October runs from cell 3 to 33; today (and
    // the selected day) is Tue Oct 13, cell 15.
    let cells: Vec<nova::CalendarDay> = (0..42)
        .map(|i: i32| {
            let count = match i {
                15 => 2,
                17 | 19 | 22 | 26 => 1,
                24 => 3,
                _ => 0,
            };
            let lead = if count > 0 {
                leads[(i as usize) % leads.len()]
            } else {
                ""
            };
            nova::CalendarDay {
                cell: nova::CalCell {
                    epoch: 20_000 + i,
                    day: if i < 3 { 28 + i } else { (i - 3) % 31 + 1 },
                    in_month: (3..34).contains(&i),
                    count,
                    selected: i == 15,
                    today: i == 15,
                },
                preview: s(if i == 15 {
                    "Harbor Lights\nPaper Moons"
                } else {
                    lead
                }),
                weekday: s(["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][i as usize % 7]),
                lead: s(lead),
                poster: if count > 0 {
                    poster(i as usize)
                } else {
                    Image::default()
                },
                artwork_identity: s(if count > 0 { lead } else { "" }),
            }
        })
        .collect();
    app.set_calendar_week(Rc::new(VecModel::from(cells[14..21].to_vec())).into());
    app.set_calendar_cells(Rc::new(VecModel::from(cells)).into());
    let release =
        |i: usize, title: &str, subtitle: &str, date: &str, group: &str| nova::CalendarRelease {
            key: s(&format!("release-{i}")),
            artwork_identity: s(&format!("release-{i}")),
            title: s(title),
            subtitle: s(subtitle),
            date: s(date),
            group: s(group),
            poster: poster(i),
            is_loaded: true,
            episode_art: false,
            // Show the agenda's air time on one row and New on another.
            air_time: s(if i == 0 { "21:00" } else { "" }),
            is_new: i == 1,
        };
    let rows = if view == 0 {
        vec![
            release(0, "Harbor Lights", "S2 E4 · The Drift", "21:00", ""),
            release(1, "Paper Moons", "S1 E7 · Low Tide", "22:00", ""),
        ]
    } else {
        vec![
            release(
                0,
                "Harbor Lights",
                "S2 E4 · The Drift",
                "Tue",
                "Today · October 13",
            ),
            release(1, "Paper Moons", "S1 E7 · Low Tide", "Tue", ""),
            release(
                2,
                "Northbound",
                "S3 E1 · Departure",
                "Thu",
                "Thursday · October 15",
            ),
            release(
                3,
                "Glass Garden",
                "S1 E2 · Seedlings",
                "Sat",
                "Saturday · October 17",
            ),
            release(
                4,
                "Signal Fires",
                "S4 E9 · Beacon",
                "Tue",
                "Tuesday · October 20",
            ),
            release(
                5,
                "Night Ferry",
                "S2 E1 · Crossing Over",
                "Thu",
                "Thursday · October 22",
            ),
        ]
    };
    app.set_calendar_rows(Rc::new(VecModel::from(rows)).into());
    app.set_calendar_later(
        Rc::new(VecModel::from(vec![
            release(2, "Northbound", "S3 E1 · Departure", "Oct 15", ""),
            release(3, "Glass Garden", "S1 E2 · Seedlings", "Oct 17", ""),
            release(4, "Signal Fires", "S4 E9 · Beacon", "Oct 20", ""),
        ]))
        .into(),
    );
}

fn profile_rows() -> slint::ModelRc<nova::ProfileRow> {
    let profiles: Vec<nova::ProfileRow> = [
        ("Ana", "A", true, (120, 72, 40), (255, 214, 170)),
        ("Marko", "M", false, (34, 80, 110), (190, 226, 255)),
        ("Kids", "K", false, (60, 100, 60), (210, 245, 200)),
    ]
    .into_iter()
    .map(|(name, initial, active, bg, fg)| nova::ProfileRow {
        id: s(&name.to_lowercase()),
        name: s(name),
        active,
        initial: s(initial),
        avatar_background: slint::Color::from_rgb_u8(bg.0, bg.1, bg.2),
        avatar_foreground: slint::Color::from_rgb_u8(fg.0, fg.1, fg.2),
    })
    .collect();
    Rc::new(VecModel::from(profiles)).into()
}

fn populate_library(app: &nova::AppWindow) {
    app.set_show_home(false);
    app.set_show_library(true);
    let names = [
        "Northbound",
        "Paper Moons",
        "Salt and Ember",
        "Glass Garden",
        "Copperline",
        "Night Ferry",
        "Low Orbit",
        "Tidewater",
        "Quiet Harbour",
        "Red Lanterns",
        "Wild Orchard",
        "Signal Fires",
    ];
    let statuses = [
        // The real keys are the English status labels.
        ("Watching", "Watching"),
        ("Completed", "Completed"),
        ("Plan to Watch", "Plan to Watch"),
        ("On Hold", "On Hold"),
        ("Dropped", "Dropped"),
    ];
    let cards: Vec<nova::MediaCard> = (0..12)
        .map(|i| nova::MediaCard {
            id: s(&format!("l{i}")),
            title: s(names[i]),
            year: s(&format!("{}", 2016 + i)),
            poster_path: s(&format!("p{i}")),
            poster: poster(i),
            is_loaded: true,
            status: s(statuses[i % 5].0),
            status_key: s(statuses[i % 5].1),
            media_type: s(if i % 2 == 0 { "series" } else { "movie" }),
            watched_count: if i % 2 == 0 { 4 } else { 0 },
            episode_count: if i % 2 == 0 { 10 } else { 0 },
            ..Default::default()
        })
        .collect();
    app.set_library(Rc::new(VecModel::from(cards)).into());
}

fn strings(items: &[&str]) -> slint::ModelRc<SharedString> {
    Rc::new(VecModel::from(
        items.iter().map(|t| s(t)).collect::<Vec<_>>(),
    ))
    .into()
}

fn populate_discover(app: &nova::AppWindow) {
    app.set_show_home(false);
    let names = [
        "Signal Fires",
        "Blue Meridian",
        "Wild Orchard",
        "The Cartographer",
        "Quiet Harbour",
        "Red Lanterns",
        "Northbound",
        "Paper Moons",
        "Salt and Ember",
        "Glass Garden",
        "Copperline",
        "Night Ferry",
        "Low Orbit",
        "Tidewater",
        "Afterglow",
        "The Relay",
    ];
    let cards: Vec<nova::MediaCard> = (0..16)
        .map(|i| nova::MediaCard {
            id: s(&format!("d{i}")),
            title: s(names[i]),
            year: s(&format!("{}", 2016 + i % 8)),
            poster_path: s(&format!("dp{i}")),
            poster: poster(i + 3),
            is_loaded: true,
            media_type: s(if i % 3 == 0 { "series" } else { "movie" }),
            ..Default::default()
        })
        .collect();
    app.set_catalog(Rc::new(VecModel::from(cards)).into());
    app.set_addon_names(strings(&["Cinemeta", "Anime Kitsu"]));
    app.set_type_names(strings(&["Movies", "Series"]));
    app.set_catalog_names(strings(&["Popular", "New", "Featured"]));
    app.set_genre_names(strings(&["All genres", "Drama", "Comedy"]));
}

fn populate_downloads(app: &nova::AppWindow) {
    app.set_show_home(false);
    app.set_show_downloads(true);
    let transfer =
        |id: &str, title: &str, details: &str, progress: f32, kind: i32| nova::DownloadEpisode {
            id: s(id),
            title: s(title),
            badge: s("↓"),
            details: s(details),
            state: 1,
            progress,
            action_label: s(if kind == 1 {
                "Pause download"
            } else {
                "Resume download"
            }),
            action_kind: kind,
            ..Default::default()
        };
    app.set_downloads_page_transfers(
        Rc::new(VecModel::from(vec![
            transfer(
                "t1",
                "Salt and Ember · S1 E3",
                "64% · 1.9 GB of 3.1 GB · 6.2 MB/s",
                0.64,
                1,
            ),
            transfer("t2", "Signal Fires", "Paused · 1.7 GB of 14.2 GB", 0.12, 2),
        ]))
        .into(),
    );
    let group =
        |id: &str, title: &str, subtitle: &str, i: usize, episodes: Vec<nova::DownloadEpisode>| {
            nova::DownloadGroup {
                id: s(id),
                title: s(title),
                subtitle: s(subtitle),
                artwork: poster(i),
                artwork_identity: s(id),
                collapsed: episodes.is_empty(),
                episodes: Rc::new(VecModel::from(episodes)).into(),
                ..Default::default()
            }
        };
    let episode = |id: &str, title: &str, badge: &str, state: i32, still: Option<usize>| {
        nova::DownloadEpisode {
            id: s(id),
            title: s(title),
            badge: s(badge),
            details: s("1.2 GB"),
            state,
            action_label: s("Play"),
            action_kind: 4,
            artwork: still
                .map(|i| art(320, 180, [40 + 30 * i as u8, 60, 90], [10, 12, 20]))
                .unwrap_or_default(),
            artwork_identity: s(if still.is_some() { id } else { "" }),
            ..Default::default()
        }
    };
    app.set_downloads_page_groups(
        Rc::new(VecModel::from(vec![
            group(
                "g1",
                "The Long Winter",
                "Season 1 · 2 episodes · 2.4 GB",
                0,
                vec![
                    episode("e1", "Pilot", "S1 E1", 2, None),
                    episode("e2", "The Thaw", "S1 E2", 0, Some(2)),
                ],
            ),
            group("g2", "Copperline", "Movie · 1 item · 2.4 GB", 4, vec![]),
            group(
                "g3",
                "Quiet Harbour",
                "Season 2 · 2 episodes · 1.8 GB",
                8,
                vec![],
            ),
        ]))
        .into(),
    );
    app.set_downloads_page_summary(s("12 downloads · 3 series · 18.4 GB"));
    app.set_downloads_page_counts(Rc::new(VecModel::from(vec![12, 5, 2, 5])).into());
}

#[test]
#[ignore = "writes design-review screenshots; run explicitly"]
fn tv_mode_screenshots() {
    i_slint_core::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: true,
            renderer_name: Some("software".into()),
        },
    )))
    .expect("platform already initialized");

    let app = new_app();
    populate_home(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "home");
    // The rows: the backend publishes the focused title into TvHero (not
    // wired in this headless window, so fill it as Rust would).
    app.set_home_kb_zone(1);
    app.set_home_kb_idx(0);
    right(&app);
    settle(400);
    save(&app, "home-row1");
    down(&app);
    right(&app);
    right(&app);
    settle(800);
    save(&app, "home-row2");
    // The rail, opened from the first card of a row.
    app.set_home_kb_idx(app.get_home_kb_idx() - 2);
    key(&app, &SharedString::from(slint::platform::Key::LeftArrow));
    settle(300);
    save(&app, "home-rail");
    app.hide().unwrap();

    let app = new_app();
    populate_detail(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "detail");
    app.set_detail_tab(3);
    settle(600);
    save(&app, "detail-episodes");
    app.hide().unwrap();

    let app = new_app();
    populate_streams(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "streams");
    app.hide().unwrap();

    // "Play on": the receiver's offers in the same selector.
    let app = new_app();
    populate_remote_streams(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "streams-playon");
    app.hide().unwrap();

    let app = new_app();
    app.set_show_home(false);
    app.set_player_open(true);
    app.set_playback_started(true);
    app.set_is_paused(false);
    app.set_position(1610.0);
    app.set_duration(2890.0);
    app.on_format_time(|value| nova::player::format_time(value as f64).into());
    app.show().unwrap();
    app.set_osd_visible(true);
    app.set_kb_active(true);
    settle(800);
    save(&app, "player");
    key(&app, &SharedString::from(slint::platform::Key::UpArrow));
    settle(300);
    save(&app, "player-timeline");
    app.hide().unwrap();

    // Search: the on-screen keyboard beside live results.
    // Opened as the rail's Search does (src/app/run.rs): route to Discover
    // and open the page in the same tick, then type without waiting.
    let app = new_app();
    app.set_discover_search_history(
        Rc::new(VecModel::from(vec![
            s("harbor"),
            s("night train"),
            s("paper moons"),
        ]))
        .into(),
    );
    app.show().unwrap();
    settle(300);
    app.invoke_navigate_section(1);
    app.set_discover_tv_search_open(true);
    settle(100);
    // "h" from the A key: right ×1 and down ×1 lands on H.
    right(&app);
    down(&app);
    key(&app, &SharedString::from(slint::platform::Key::Return));
    assert_eq!(
        app.get_search_text().as_str(),
        "h",
        "the keyboard holds the focus"
    );
    app.set_search_text(SharedString::new());
    settle(400);
    save(&app, "search-empty");
    app.set_search_text(s("har"));
    let found: Vec<nova::MediaCard> = ["Harbor Lights", "Cold Harbor", "The Orchard"]
        .iter()
        .enumerate()
        .map(|(i, title)| nova::MediaCard {
            id: s(&format!("r{i}")),
            title: s(title),
            year: s(["2021", "2017", "2019"][i]),
            media_type: s(if i == 2 { "movie" } else { "series" }),
            poster: poster(i + 1),
            is_loaded: true,
            ..Default::default()
        })
        .collect();
    app.set_search_results(Rc::new(VecModel::from(found)).into());
    settle(300);
    // Walk right across the keyboard into the first result.
    for _ in 0..6 {
        right(&app);
    }
    settle(300);
    save(&app, "search");
    // Back returns from the results to the keys, then closes the page.
    key(&app, &SharedString::from(slint::platform::Key::Escape));
    key(&app, &SharedString::from(slint::platform::Key::Escape));
    assert!(!app.get_discover_tv_search_open());
    app.hide().unwrap();

    // Settings: the two-pane list.
    let app = new_app();
    app.set_show_home(false);
    app.set_show_settings(true);
    app.show().unwrap();
    settle(800);
    save(&app, "settings");
    app.set_settings_selected_id(3);
    settle(600);
    save(&app, "settings-display");
    app.hide().unwrap();

    // Calendar: the week strip heading the week's releases.
    let app = new_app();
    populate_calendar(&app, 1);
    app.show().unwrap();
    settle(800);
    save(&app, "calendar");
    app.hide().unwrap();

    let app = new_app();
    populate_downloads(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "downloads");
    app.hide().unwrap();

    let app = new_app();
    populate_library(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "library");
    app.hide().unwrap();

    let app = new_app();
    populate_discover(&app);
    app.show().unwrap();
    settle(800);
    save(&app, "discover");
    app.hide().unwrap();

    // First-run onboarding, first step.
    let app = new_app();
    app.set_onboarding_visible(true);
    app.set_onboarding_step(0);
    app.show().unwrap();
    settle(800);
    save(&app, "onboarding");
    app.hide().unwrap();

    // The profile picker.
    let app = new_app();
    app.set_show_home(false);
    app.set_more_open(true);
    app.set_profiles_open(true);
    app.set_profiles(profile_rows());
    app.show().unwrap();
    settle(800);
    save(&app, "profiles");
    app.hide().unwrap();
}

fn publish_hero(app: &nova::AppWindow, key: &str, title: &str, art_index: usize) {
    let hero = app.global::<nova::TvHero>();
    hero.set_title(s(title));
    hero.set_kind(s(if key.starts_with("movie") {
        "Movie"
    } else {
        "Series"
    }));
    hero.set_meta(s("2021  ·  52 min  ·  ★ 8.4  ·  Drama · Mystery"));
    hero.set_description(s("A coast-guard dispatcher in a storm-battered port town starts receiving distress calls from ships that sank decades ago, and the town's oldest families would rather she stopped listening."));
    let (a, b) = PALETTE[art_index % PALETTE.len()];
    hero.set_backdrop(art(1280, 720, a, b));
    hero.set_key(s(key));
}
