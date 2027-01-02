use super::*;

fn settle_test_projection(bridge: &Bridge) {
    let until = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        profiles::invoke_account(|| slint::quit_event_loop().unwrap()).unwrap();
        slint::run_event_loop().unwrap();
        let state = bridge.shared.lock().unwrap();
        if state.search_projection.published == state.search_projection.requested {
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "search projection did not settle: requested={} published={} model_revision={} memory_revision={} scope={} published_scope={:?} raw={} basis={} model={}",
            state.search_projection.requested,
            state.search_projection.published,
            state.search_projection.model_revision,
            state.search_projection.memory_revision,
            state.unified_search.projection_local().scope,
            state.search_projection.published_scope,
            state.search_previews.len(),
            state.search_projection.frame.keys.len(),
            bridge.app().unwrap().get_search_results().row_count()
        );
        drop(state);
        std::thread::yield_now();
    }
}

fn blocked_projection_invalidation_case(name: &str, case: &str) {
    super::super::profile_actions_tests::isolated(name, |fixture| {
        let bridge = &fixture.bridge;
        let original_owner = profiles::ProfileStore::capture();
        let app = bridge.app().unwrap();
        let bob = (case == "profile").then(|| profiles::create("Projection Bob").unwrap());
        {
            let mut state = bridge.shared.lock().unwrap();
            state.search = "N".into();
            state.search_generation = 81;
            state.search_targets = vec![search_target("owner")];
            state.installed = vec![Installed {
                url: state.search_targets[0].addon_url.clone(),
                label: "Fixture".into(),
                enabled: true,
                available: true,
                configure_ok: None,
                generation: 1,
                manifest: serde_json::from_value(serde_json::json!({
                    "id":"fixture", "name":"Fixture", "version":"1", "types":["movie"],
                    "resources":[], "catalogs":[]
                }))
                .unwrap(),
            }];
        }
        app.set_discover_search_open(true);
        // One-character local query registers the real semantic clock while
        // avoiding a corpus scan; admission still uses the actual callback.
        bridge.refresh_local_search("N");
        settle_test_projection(bridge);
        let (entered, waiting) = std::sync::mpsc::sync_channel(1);
        let (release, blocked) = std::sync::mpsc::sync_channel(1);
        let blocked = Mutex::new(blocked);
        let once = AtomicBool::new(true);
        *SEARCH_PROJECTION_TEST_GATE.lock().unwrap() = Some(Arc::new(move || {
            if once.swap(false, Ordering::AcqRel) {
                entered.send(()).unwrap();
                blocked
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap();
            }
        }));
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SEARCH_PROJECTION_TEST_GATE.lock().unwrap().take();
            }
        }
        let _reset = Reset;
        bridge.shared.lock().unwrap().search_pending_requests = 1;
        bridge.search_test_admit_page(81, vec![search_meta("tt9911000", "Needle revoked")]);
        waiting.recv_timeout(Duration::from_secs(15)).unwrap();
        match case {
            "query" => bridge.search_edited("M"),
            "scope" => bridge.pick_search_scope(2),
            "profile" => {
                bridge.switch_profile(bob.as_ref().unwrap());
                bridge.wait_profile_activation();
                assert!(app.get_profiles_error().is_empty());
                bridge.search_edited("M");
            }
            "policy" => {
                profile_policy::save(
                    &profiles::ProfileStore::capture(),
                    &profile_policy::ProfilePolicy {
                        restricted: true,
                        pin: "1234".into(),
                        ..Default::default()
                    },
                )
                .unwrap();
                bridge.repaint_search();
            }
            "removed-addon" => {
                let mut state = bridge.shared.lock().unwrap();
                state.installed.clear();
                state.search_targets.clear();
                state.search_pending_requests = 0;
                drop(state);
                bridge.repaint_search();
            }
            _ => unreachable!(),
        }
        assert_eq!(app.get_search_results().row_count(), 0);
        release.send(()).unwrap();
        settle_test_projection(bridge);
        assert!(
            bridge.shared.lock().unwrap().search_previews.is_empty(),
            "{case}"
        );
        assert_eq!(app.get_search_results().row_count(), 0, "{case}");
        if matches!(case, "query" | "profile") {
            for owner in [original_owner, profiles::ProfileStore::capture()] {
                let history: Vec<SearchHistoryEntry> = owner
                    .read("discover:search_history:v2")
                    .unwrap()
                    .map(|raw| serde_json::from_str(&raw).unwrap())
                    .unwrap_or_default();
                assert!(
                    history.iter().all(|entry| entry.query != "N"),
                    "rejected {case} preparation must not write its old query history"
                );
            }
        }
    });
}
macro_rules! blocked_projection_case {
    ($name:ident, $case:literal) => {
        #[test]
        fn $name() {
            blocked_projection_invalidation_case(
                concat!(module_path!(), "::", stringify!($name)),
                $case,
            );
        }
    };
}
blocked_projection_case!(projection_blocked_search_edit_rejects_old_rows, "query");
blocked_projection_case!(projection_blocked_scope_change_rejects_old_rows, "scope");
blocked_projection_case!(
    projection_blocked_profile_switch_rejects_old_rows,
    "profile"
);
blocked_projection_case!(projection_blocked_policy_change_rejects_old_rows, "policy");
blocked_projection_case!(
    projection_blocked_addon_removal_rejects_old_rows,
    "removed-addon"
);

#[test]
fn projection_memory_overlay_keeps_local_cap_and_focused_identity() {
    super::super::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::projection_memory_overlay_keeps_local_cap_and_focused_identity"
        ),
        |fixture| {
            let bridge = &fixture.bridge;
            let app = bridge.app().unwrap();
            let entry = |at: usize| {
                serde_json::from_value::<LibraryEntry>(serde_json::json!({
                    "id": format!("tt{}", 2000000 + at), "type_":"movie", "name": format!("Needle {at:03}")
                })).unwrap()
            };
            {
                let mut state = bridge.shared.lock().unwrap();
                state.search = "Needle".into();
                state.search_generation = 45;
                state.search_pending_requests = 1;
                state.search_targets = vec![search_target("owner")];
                state.entries = (100..250).map(entry).collect();
            }
            app.set_discover_search_open(true);
            bridge.refresh_local_search("Needle");
            bridge.pick_search_scope(0);
            bridge.search_test_admit_page(45, vec![]);
            settle_test_projection(bridge);
            assert_eq!(app.get_search_results().row_count(), 150);
            app.set_kb_active(true);
            app.set_discover_kb_zone(3);
            app.set_discover_kb_idx(10);
            let focused = app.get_search_results().row_data(10).unwrap().id;
            bridge.shared.lock().unwrap().entries.push(entry(0));
            bridge.repaint_search_memory();
            let model = app.get_search_results();
            assert_eq!(model.row_count(), 150);
            assert_eq!(model.row_data(0).unwrap().title.as_str(), "Needle 000");
            assert_eq!(model.row_data(149).unwrap().title.as_str(), "Needle 248");
            assert_eq!(
                model
                    .row_data(app.get_discover_kb_idx() as usize)
                    .unwrap()
                    .id,
                focused
            );
            settle_test_projection(bridge);
            assert_eq!(model.row_count(), 150);
            assert_eq!(model.row_data(0).unwrap().title.as_str(), "Needle 000");
            assert_eq!(model.row_data(149).unwrap().title.as_str(), "Needle 248");
            assert_eq!(
                model
                    .row_data(app.get_discover_kb_idx() as usize)
                    .unwrap()
                    .id,
                focused
            );
        },
    );
}

#[test]
fn projection_preserves_admitted_title_and_direct_image_across_replans() {
    super::super::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::projection_preserves_admitted_title_and_direct_image_across_replans"
        ),
        |fixture| {
            let bridge = &fixture.bridge;
            let app = bridge.app().unwrap();
            {
                let mut state = bridge.shared.lock().unwrap();
                state.search = "Needle".into();
                state.search_generation = 44;
                state.search_pending_requests = 1;
                state.search_targets = vec![search_target("owner")];
                state.entries = serde_json::from_value(serde_json::json!([
                    {"id":"tt10001", "type_":"movie", "name":"Needle saved old"}
                ]))
                .unwrap();
            }
            app.set_discover_search_open(true);
            bridge.refresh_local_search("Needle");
            bridge.pick_search_scope(0);
            bridge.search_test_admit_page(44, vec![search_meta("tt10001", "Needle provider")]);
            settle_test_projection(bridge);
            assert_eq!(
                app.get_search_results().row_data(0).unwrap().title.as_str(),
                "Needle saved old"
            );
            let (entered, waiting) = std::sync::mpsc::sync_channel(1);
            let (release, blocked) = std::sync::mpsc::sync_channel(1);
            let blocked = Mutex::new(blocked);
            let once = AtomicBool::new(true);
            *SEARCH_PROJECTION_TEST_GATE.lock().unwrap() = Some(Arc::new(move || {
                if once.swap(false, Ordering::AcqRel) {
                    entered.send(()).unwrap();
                    blocked
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(30))
                        .unwrap();
                }
            }));
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    SEARCH_PROJECTION_TEST_GATE.lock().unwrap().take();
                }
            }
            let _reset = Reset;
            bridge.repaint_search();
            waiting.recv_timeout(Duration::from_secs(15)).unwrap();
            let model = app.get_search_results();
            let mut row = model.row_data(0).unwrap();
            row.poster_path = "memory://newer-ui05".into();
            row.poster = slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                &[3u8, 7, 11, 255],
                1,
                1,
            ));
            row.is_loaded = true;
            model.set_row_data(0, row);
            bridge.shared.lock().unwrap().entries[0].name = "Needle accepted title".into();
            bridge.repaint_search_memory();
            assert_eq!(
                model.row_data(0).unwrap().title.as_str(),
                "Needle accepted title"
            );
            assert_eq!(
                model.row_data(0).unwrap().poster_path.as_str(),
                "memory://newer-ui05"
            );
            release.send(()).unwrap();
            settle_test_projection(bridge);
            // A second ordinary projection must retain the memory URL too,
            // rather than reverting after its first preservation receipt.
            bridge.repaint_search();
            settle_test_projection(bridge);
            let row = app.get_search_results().row_data(0).unwrap();
            assert_eq!(row.title.as_str(), "Needle accepted title");
            assert_eq!(row.poster_path.as_str(), "memory://newer-ui05");
            assert!(row.is_loaded);
            assert_eq!(row.poster.to_rgba8().unwrap().as_bytes(), &[3, 7, 11, 255]);
            assert_eq!(
                bridge.shared.lock().unwrap().entries[0].name,
                "Needle accepted title"
            );
        },
    );
}

#[test]
fn projection_source_authority_change_retracts_running_and_pending_pages() {
    super::super::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::projection_source_authority_change_retracts_running_and_pending_pages"
        ),
        |fixture| {
            let bridge = &fixture.bridge;
            let app = bridge.app().unwrap();
            {
                let mut state = bridge.shared.lock().unwrap();
                state.search = "Needle".into();
                state.search_generation = 41;
                state.search_pending_requests = 2;
                state.search_targets = vec![search_target("owner")];
                state.installed = vec![Installed {
                    url: state.search_targets[0].addon_url.clone(),
                    label: "Fixture".into(),
                    enabled: true,
                    available: true,
                    configure_ok: None,
                    generation: 1,
                    manifest: serde_json::from_value(serde_json::json!({
                        "id":"fixture", "name":"Fixture", "version":"1", "types":["movie"],
                        "resources":[], "catalogs":[]
                    }))
                    .unwrap(),
                }];
            }
            app.set_discover_search_open(true);
            let (entered, waiting) = std::sync::mpsc::sync_channel(1);
            let (release, blocked) = std::sync::mpsc::sync_channel(1);
            let blocked = Mutex::new(blocked);
            let once = AtomicBool::new(true);
            *SEARCH_PROJECTION_TEST_GATE.lock().unwrap() = Some(Arc::new(move || {
                if once.swap(false, Ordering::AcqRel) {
                    entered.send(()).unwrap();
                    blocked
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(30))
                        .unwrap();
                }
            }));
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    SEARCH_PROJECTION_TEST_GATE.lock().unwrap().take();
                }
            }
            let _reset = Reset;
            bridge
                .search_test_admit_page(41, vec![search_meta("tt10001", "Needle revoked active")]);
            waiting.recv_timeout(Duration::from_secs(15)).unwrap();
            bridge
                .search_test_admit_page(41, vec![search_meta("tt10002", "Needle revoked queued")]);
            // No query/search generation change: authority alone invalidates
            // both the running accumulator and the coalesced old page.
            bridge.shared.lock().unwrap().installed[0].generation = 2;
            bridge.repaint_search();
            assert_eq!(app.get_search_results().row_count(), 0);
            release.send(()).unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(15);
            loop {
                profiles::invoke_account(|| slint::quit_event_loop().unwrap()).unwrap();
                slint::run_event_loop().unwrap();
                let state = bridge.shared.lock().unwrap();
                if state.search_projection.published == state.search_projection.requested {
                    break;
                }
                drop(state);
                assert!(
                    std::time::Instant::now() < until,
                    "authority projection did not settle"
                );
                std::thread::yield_now();
            }
            let state = bridge.shared.lock().unwrap();
            assert!(state.search_previews.is_empty());
            assert!(state.search_targets[0].results.is_empty());
            assert_eq!(state.search_pending_requests, 0);
            assert_eq!(state.search_projection.last_sources[0].generation, 2);
            assert_eq!(app.get_search_results().row_count(), 0);
        },
    );
}

#[test]
fn projection_header_cache_isolated_across_equal_metadata_stamps() {
    let mut worker = SearchProjectionProcessor::default();
    let owner = |instance| ("same-profile".into(), 7, instance, 11, "Needle".into());
    let typed = ("movie".into(), "tt123".into());
    let numeric_stamp = (19, 0);
    assert!(worker.select_owner(owner(1)));
    worker.header_stamp = Some(numeric_stamp);
    worker
        .headers
        .insert(typed.clone(), Some("old-owner-url".into()));
    worker.header_order.push_back(typed.clone());
    worker.header_bytes = 100;
    assert!(!worker.select_owner(owner(1)));
    assert!(worker.headers.contains_key(&typed));
    assert!(worker.select_owner(owner(2)));
    assert!(worker.headers.is_empty());
    assert!(worker.header_order.is_empty());
    assert_eq!(worker.header_bytes, 0);
    assert_eq!(worker.header_stamp, None);
    // Equal numeric revisions in the new owner cannot hit the old URL.
    worker.header_stamp = Some(numeric_stamp);
    worker
        .headers
        .insert(typed.clone(), Some("new-owner-url".into()));
    let source = SearchSourceReceipt {
        url: "https://owner.example".into(),
        generation: 1,
        enabled: true,
        available: true,
    };
    assert!(
        worker
            .replace_sources(std::slice::from_ref(&source))
            .is_some()
    );
    assert!(worker.headers.is_empty());
    worker.header_stamp = Some(numeric_stamp);
    worker
        .headers
        .insert(typed.clone(), Some("before-authority-change".into()));
    let mut replaced = source;
    replaced.generation = 2;
    assert!(
        worker
            .replace_sources(std::slice::from_ref(&replaced))
            .is_some()
    );
    assert!(worker.headers.is_empty());
    assert_eq!(worker.header_stamp, None);
}

#[test]
fn projection_plan_preserves_legacy_edit_sequence() {
    fn key(value: usize) -> SearchResultKey {
        ("movie".into(), value.to_string(), String::new())
    }
    fn reference(old: &[SearchResultKey], new: &[SearchResultKey]) -> Vec<SearchModelEdit> {
        let mut keys = old.to_vec();
        let mut edits = Vec::new();
        for (at, key) in new.iter().enumerate() {
            if keys.get(at) != Some(key) {
                if let Some(from) = keys
                    .iter()
                    .enumerate()
                    .skip(at + 1)
                    .find_map(|(index, old)| (old == key).then_some(index))
                {
                    let key = keys.remove(from);
                    keys.insert(at, key);
                    edits.push(SearchModelEdit::Move(from, at));
                } else {
                    keys.insert(at, key.clone());
                    edits.push(SearchModelEdit::Insert(at));
                }
            }
            edits.push(SearchModelEdit::Set(at));
        }
        while keys.len() > new.len() {
            keys.pop();
            edits.push(SearchModelEdit::Remove(keys.len()));
        }
        edits
    }
    let mut seed = 0xa0761d6478bd642fu64;
    for _ in 0..2000 {
        let mut old = Vec::new();
        let mut new = Vec::new();
        for value in 0..48 {
            seed ^= seed << 7;
            seed ^= seed >> 9;
            if seed & 1 != 0 {
                old.push(key(value));
            }
            if seed & 2 != 0 {
                new.push(key(value));
            }
        }
        for at in (1..new.len()).rev() {
            seed ^= seed << 7;
            seed ^= seed >> 9;
            let other = seed as usize % (at + 1);
            new.swap(at, other);
        }
        assert_eq!(search_edit_plan(&old, &new), reference(&old, &new));
    }
}

#[test]
fn projection_entry_capture_tracks_searchable_deltas_only() {
    let mut view = SearchProjectionView::default();
    let mut entry: LibraryEntry = serde_json::from_value(serde_json::json!({
        "id": "tt-ui05", "type_": "movie", "name": "Signal", "year": "2020",
        "poster_url": "old"
    }))
    .unwrap();
    view.capture_entries(std::slice::from_ref(&entry));
    let revision = view.memory_revision;
    assert!(
        !view
            .entry_deltas
            .values()
            .next()
            .unwrap()
            .as_ref()
            .unwrap()
            .poster_admitted
    );
    view.capture_entries(std::slice::from_ref(&entry));
    assert_eq!(view.memory_revision, revision);
    entry.categories.push("New category".into());
    view.capture_entries(std::slice::from_ref(&entry));
    assert_eq!(view.memory_revision, revision);
    entry.name = "Signal changed".into();
    view.capture_entries(std::slice::from_ref(&entry));
    assert_eq!(view.memory_revision, revision + 1);
    entry.poster_url = "new".into();
    view.capture_entries(std::slice::from_ref(&entry));
    let typed = ("movie".into(), "tt-ui05".into());
    assert!(view.entry_deltas[&typed].as_ref().unwrap().poster_admitted);
    view.capture_entries(&[]);
    assert!(view.entry_deltas[&typed].is_none());
}

fn matrix_distance_reference(left: &[char], right: &[char]) -> usize {
    let mut distances = vec![vec![0; right.len() + 1]; left.len() + 1];
    for (index, row) in distances.iter_mut().enumerate() {
        row[0] = index;
    }
    for (index, distance) in distances[0].iter_mut().enumerate() {
        *distance = index;
    }

    for left_index in 1..=left.len() {
        for right_index in 1..=right.len() {
            let substitution_cost = usize::from(left[left_index - 1] != right[right_index - 1]);
            distances[left_index][right_index] = (distances[left_index - 1][right_index] + 1)
                .min(distances[left_index][right_index - 1] + 1)
                .min(distances[left_index - 1][right_index - 1] + substitution_cost);
            if left_index > 1
                && right_index > 1
                && left[left_index - 1] == right[right_index - 2]
                && left[left_index - 2] == right[right_index - 1]
            {
                distances[left_index][right_index] = distances[left_index][right_index]
                    .min(distances[left_index - 2][right_index - 2] + 1);
            }
        }
    }
    distances[left.len()][right.len()]
}

fn matrix_search_score_reference(query: &str, title: &str, year: Option<&str>) -> u32 {
    let query = normalize_search_text(query);
    let title = normalize_search_text(title);
    if query.is_empty() || title.is_empty() {
        return 0;
    }

    let mut title_and_year = title.clone();
    if let Some(year) = year {
        let year = normalize_search_text(year);
        if !year.is_empty() {
            title_and_year.push(' ');
            title_and_year.push_str(&year);
        }
    }

    if query == title {
        return 1_000_000;
    }
    if query == title_and_year {
        return 990_000;
    }

    let suffix_len = title_and_year
        .chars()
        .count()
        .saturating_sub(query.chars().count());
    if title.starts_with(&query) || title_and_year.starts_with(&query) {
        return 900_000u32.saturating_sub(suffix_len.min(10_000) as u32);
    }

    let padded_title = format!(" {title_and_year} ");
    let padded_query = format!(" {query} ");
    if let Some(position) = padded_title.find(&padded_query) {
        return 820_000u32.saturating_sub(position.min(10_000) as u32 * 10);
    }

    let query_tokens: Vec<&str> = query.split_whitespace().collect();
    let title_tokens: Vec<&str> = title_and_year.split_whitespace().collect();
    if query_tokens.is_empty() || title_tokens.is_empty() {
        return 0;
    }

    // Match exact tokens first and then the strongest remaining fuzzy pairs.
    // This is a one-to-one assignment, so one generic title word cannot stand
    // in for several query words. Short words stay exact-only to avoid noisy
    // fuzzy hits such as matching unrelated three-letter titles.
    let mut candidates = Vec::new();
    for (query_index, query_token) in query_tokens.iter().enumerate() {
        for (title_index, title_token) in title_tokens.iter().enumerate() {
            let similarity = if query_token == title_token {
                1_000
            } else if query_token.chars().all(char::is_numeric)
                || query_token.chars().count() < 4
                || title_token.chars().count() < 4
            {
                0
            } else {
                matrix_similarity_reference(query_token, title_token)
            };
            if similarity == 1_000 || similarity >= 700 {
                candidates.push((similarity, query_index, title_index));
            }
        }
    }
    candidates.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });

    let mut used_query = vec![false; query_tokens.len()];
    let mut used_title = vec![false; title_tokens.len()];
    let mut matches = Vec::new();
    for (similarity, query_index, title_index) in candidates {
        if !used_query[query_index] && !used_title[title_index] {
            used_query[query_index] = true;
            used_title[title_index] = true;
            matches.push((query_index, title_index, similarity));
        }
    }

    let exact_hits = matches
        .iter()
        .filter(|(_, _, score)| *score == 1_000)
        .count();
    let fuzzy_hits = matches.len() - exact_hits;
    if matches.len() == query_tokens.len() {
        if fuzzy_hits == 0 {
            return 720_000;
        }
        let average_fuzzy = matches
            .iter()
            .filter(|(_, _, score)| *score < 1_000)
            .map(|(_, _, score)| *score)
            .sum::<u32>()
            / fuzzy_hits as u32;
        return 600_000 + exact_hits.min(20) as u32 * 1_000 + average_fuzzy / 20;
    }

    // Partial matching needs at least two useful tokens and roughly two
    // thirds of the query. This keeps a shared word from ranking above a
    // complete typo-tolerant title match.
    if matches.len() > 1 && matches.len() * 3 >= query_tokens.len() * 2 {
        return 300_000
            + (matches.len() as u32 * 100_000 / query_tokens.len() as u32)
            + exact_hits.min(20) as u32 * 1_000;
    }

    // Compare the whole query with short title-word windows for joined or
    // split names (for example "spiderman" / "spider man"). Keep numeric
    // tokens exact even in this fallback.
    let numeric_tokens_match = query_tokens
        .iter()
        .filter(|token| token.chars().all(char::is_numeric))
        .all(|query_token| title_tokens.contains(query_token));
    if query.chars().count() < 3 || !numeric_tokens_match {
        return 0;
    }
    let min_window = query_tokens.len().saturating_sub(1).max(1);
    let max_window = (query_tokens.len() + 1).min(title_tokens.len());
    if min_window > max_window {
        return 0;
    }
    let mut best_similarity = 0;
    for width in min_window..=max_window {
        for start in 0..=title_tokens.len() - width {
            let window = title_tokens[start..start + width].join(" ");
            best_similarity = best_similarity.max(matrix_similarity_reference(&query, &window));
        }
    }
    if best_similarity >= 750 {
        550_000 + best_similarity * 100
    } else {
        0
    }
}

fn matrix_similarity_reference(left: &str, right: &str) -> u32 {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let max_len = left.len().max(right.len());
    if max_len == 0 {
        return 1_000;
    }
    let distance = matrix_distance_reference(&left, &right).min(max_len);
    ((max_len - distance) * 1_000 / max_len) as u32
}

#[test]
fn fuzzy_three_rows_match_matrix_exhaustively() {
    let mut strings = vec![Vec::new()];
    for length in 1..=5 {
        for bits in 0..1usize << length {
            strings.push(
                (0..length)
                    .map(|bit| if bits & (1 << bit) == 0 { 'a' } else { 'b' })
                    .collect(),
            );
        }
    }
    let mut pairs = 0;
    for left in &strings {
        for right in &strings {
            assert_eq!(
                damerau_levenshtein(left, right),
                matrix_distance_reference(left, right),
                "{left:?} / {right:?}"
            );
            pairs += 1;
        }
    }
    assert_eq!(pairs, 3_969);
}

#[test]
fn fuzzy_three_rows_match_matrix_for_unicode_and_random_sequences() {
    for (left, right, expected) in [
        ("", "", 0),
        ("", "猫🙂", 2),
        ("a", "", 1),
        ("abc", "abxc", 1),
        ("abc", "ac", 1),
        ("abc", "axc", 1),
        ("ab", "ba", 1),
        ("aab", "aba", 1),
        ("猫🙂", "🙂猫", 1),
        ("café", "cafe\u{301}", 2),
        ("é", "e\u{301}", 2),
        ("CA", "ABC", 3), // OSA differs from unrestricted Damerau here.
        ("👩\u{200d}💻", "💻\u{200d}👩", 2),
    ] {
        let a: Vec<_> = left.chars().collect();
        let b: Vec<_> = right.chars().collect();
        assert_eq!(
            damerau_levenshtein(&a, &b),
            expected,
            "{left:?} / {right:?}"
        );
        assert_eq!(
            damerau_levenshtein(&a, &b),
            matrix_distance_reference(&a, &b)
        );
        assert_eq!(
            normalized_edit_similarity(left, right),
            matrix_similarity_reference(left, right)
        );
    }
    let alphabet = [
        'a',
        'b',
        'é',
        '\u{301}',
        '猫',
        '🙂',
        '\u{200d}',
        'Ж',
        'ß',
        '\u{10ffff}',
        '\0',
    ];
    let mut seed = 0x0a51_6d27_f389_42bcu64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    for _ in 0..4_096 {
        let left_len = next() % 97;
        let right_len = next() % 97;
        let left: Vec<_> = (0..left_len)
            .map(|_| alphabet[next() % alphabet.len()])
            .collect();
        let right: Vec<_> = (0..right_len)
            .map(|_| alphabet[next() % alphabet.len()])
            .collect();
        assert_eq!(
            damerau_levenshtein(&left, &right),
            matrix_distance_reference(&left, &right),
            "{left:?} / {right:?}"
        );
        assert_eq!(
            damerau_levenshtein(&right, &left),
            matrix_distance_reference(&left, &right)
        );
    }
}

#[test]
fn fuzzy_three_rows_preserve_thousand_title_scores_and_stable_ranking() {
    let titles = [
        "Star Wars",
        "Star Trek",
        "Spider Man",
        "Amélie",
        "猫の映画",
        "Život",
        "Movie",
        "Repeated repeated",
        "🙂 Adventure",
        "Straße",
    ];
    let corpus: Vec<_> = (0..1_000)
        .map(|index| {
            (
                titles[index % titles.len()],
                format!("{}", 1980 + index % 47),
            )
        })
        .collect();
    for query in [
        "satr wars",
        "star war",
        "wars star",
        "spiderman",
        "Amelie",
        "猫の映",
        "žviot",
        "Movie 2020",
        "Repeated",
        "🙂 adventrue",
        "STRASSE",
        "",
        "ab",
        "a",
    ] {
        let new_scores: Vec<_> = corpus
            .iter()
            .map(|(title, year)| search_match_score(query, title, Some(year)))
            .collect();
        let old_scores: Vec<_> = corpus
            .iter()
            .map(|(title, year)| matrix_search_score_reference(query, title, Some(year)))
            .collect();
        assert_eq!(new_scores, old_scores, "{query}");
        let mut new_order: Vec<_> = (0..corpus.len()).collect();
        let mut old_order = new_order.clone();
        new_order.sort_by_key(|&index| std::cmp::Reverse(new_scores[index]));
        old_order.sort_by_key(|&index| std::cmp::Reverse(old_scores[index]));
        assert_eq!(new_order, old_order, "{query}");
    }
}

fn grouping_preview(id: &str, parent: &str, season: u32, owner: &str) -> MetaPreview {
    serde_json::from_value(serde_json::json!({"id":id,"type":"series","name":id,"poster":format!("https://images.invalid/{id}.jpg"),"novaSourceUrl":owner,"novaCatalogGrouping":{"version":1,"kind":"series_member","parentIds":[parent],"season":season}})).unwrap()
}

fn grouping_key(owner: &str) -> CatalogGroupingKey {
    CatalogGroupingKey {
        addon_url: owner.into(),
        type_: "series".into(),
        catalog_id: "anime".into(),
        surface: CatalogSurface::Discover,
    }
}

#[test]
fn grouped_backfill_distinguishes_novel_collapsed_repeated_empty_failed_and_budget_pages() {
    let key = grouping_key("https://owner.invalid");
    let mut pages = PageState::default();
    for index in 0..GROUPING_BACKFILL_PAGES {
        assert!(pages.accept(
            key.clone(),
            &[grouping_preview(
                &format!("mal:{index}"),
                "tt1",
                1,
                &key.addon_url
            )],
            index > 0
        ));
        let fetch = pages.should_backfill(CatalogGroupingMode::Series, 1, 1, true);
        assert_eq!(fetch, index + 1 < GROUPING_BACKFILL_PAGES);
    }
    assert!(pages.paused());
    assert!(!pages.terminal());
    assert!(pages.resume());
    assert_eq!(pages.pages_in_wave, 0);
    assert!(!pages.accept(
        key.clone(),
        &[grouping_preview("mal:1", "tt1", 1, &key.addon_url)],
        true
    ));
    assert_eq!(pages.stop, PageStop::Repeated);
    assert!(pages.terminal());
    assert!(!pages.resume());
    assert!(!pages.accept(key.clone(), &[], false));
    assert_eq!(pages.stop, PageStop::Empty);
    pages.stop = PageStop::Failed;
    assert!(pages.resume());
    assert_eq!(pages.stop, PageStop::Ready);
    // Reprojection with unchanged full visible content is not a collapsed page.
    assert!(!pages.should_backfill(CatalogGroupingMode::Series, 40, 40, false));
    assert!(!pages.should_backfill(CatalogGroupingMode::Original, 1, 1, true));
}

#[test]
fn raw_catalog_dedup_uses_exact_owner_type_and_native_identity() {
    let first = grouping_preview("opaque:one", "tt1", 1, "https://first.invalid/key");
    let second = grouping_preview("opaque:one", "tt1", 1, "https://second.invalid/key");
    let mut raw = vec![];
    append_catalog_raw(&mut raw, vec![first.clone(), second.clone(), first]);
    assert_eq!(raw.len(), 2);
    assert_eq!(
        catalog_source_identity(&raw[0]).addon_url,
        "https://first.invalid/key"
    );
    assert_eq!(
        catalog_source_identity(&raw[1]).addon_url,
        "https://second.invalid/key"
    );
    let mut pages = PageState::default();
    let key = grouping_key("https://first.invalid/key");
    assert!(pages.accept(key.clone(), &raw, false));
    raw.reverse();
    assert!(
        !pages.accept(key, &raw, true),
        "a reordered repeated response is still a repeated page"
    );
}

#[test]
fn focused_member_and_virtual_season_remap_to_owning_group() {
    let one = SourceIdentity {
        addon_url: "https://one.invalid/key".into(),
        media_type: "series".into(),
        id: "native:1".into(),
    };
    let two = SourceIdentity {
        id: "native:2".into(),
        ..one.clone()
    };
    let other_owner = SourceIdentity {
        addon_url: "https://two.invalid/key".into(),
        ..two.clone()
    };
    let anchor = CatalogAnchor {
        index: 5,
        display_key: "old".into(),
        members: vec![two.clone()],
        season: Some(2),
    };
    let groups = [
        ("wrong-owner".into(), vec![other_owner], Some(2)),
        ("season-one".into(), vec![one.clone(), two.clone()], Some(1)),
        ("season-two".into(), vec![one, two], Some(2)),
    ];
    assert_eq!(locate_catalog_anchor(&anchor, &groups), 2);
    let series = [("parent".into(), groups[2].1.clone(), None)];
    assert_eq!(locate_catalog_anchor(&anchor, &series), 0);
}

#[test]
fn grouping_discover_reprojects_raw_keeps_owner_cursor_focus_and_pixels() {
    const CHILD: &str = "NOVA_TEST_CATALOG_GROUPING_CHILD";
    let Ok(root) = std::env::var(CHILD) else {
        let root =
            std::env::temp_dir().join(format!("nova-catalog-grouping-{}", std::process::id()));
        let result = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","app::catalog::tests::grouping_discover_reprojects_raw_keeps_owner_cursor_focus_and_pixels","--nocapture"]).env(CHILD,&root).output().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let root = PathBuf::from(root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    storage::init_at(&root);
    let app = AppWindow::new().unwrap();
    app.window().show().unwrap();
    let player = crate::player::Player::setup(&app);
    let downloads = DownloadCoordinator::new(root.join("downloads"));
    #[cfg(feature = "desktop")]
    let bridge = {
        Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(7)),
            player,
            downloads,
        )
    };
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(7)),
        player,
        downloads,
    );
    let owner = "https://owner.invalid/secret";
    {
        let mut state = bridge.shared.lock().unwrap();
        state.type_defs = vec![TypeDef {
            type_: "series".into(),
            label: "Series".into(),
            catalogs: vec![CatDef {
                id: "anime".into(),
                addon_url: owner.into(),
                supports_skip: false,
                genre_options: vec![],
                label: "Same addon label".into(),
                addon_label: "Same addon label".into(),
            }],
        }];
        state.cache_settings.catalog_grouping_default = CatalogGroupingMode::Series;
    }
    let first = grouping_preview("mal:1", "tt1", 1, owner);
    let second = grouping_preview("kitsu:2", "tt1", 2, owner);
    bridge.apply_catalog(7, vec![first.clone(), second], false);
    assert_eq!(app.get_catalog().row_count(), 1);
    let old_key = catalog_grouping::display_key(&bridge.shared.lock().unwrap().previews[0]);
    app.invoke_set_card_poster(
        0,
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(1, 1)),
    );
    assert!(app.get_catalog().row_data(0).unwrap().is_loaded);
    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .catalog_grouping_default = CatalogGroupingMode::Original;
    bridge.reproject_catalog_grouping_discover();
    assert_eq!(app.get_catalog().row_count(), 2);
    assert!(app.get_catalog().row_data(0).unwrap().is_loaded);
    assert!(!bridge.catalog_poster_slot_matches(7, 0, &old_key, first.poster.as_deref().unwrap()));
    app.set_discover_kb_idx(1);
    bridge.apply_catalog(
        7,
        vec![first, grouping_preview("anilist:3", "tt3", 1, owner)],
        true,
    );
    {
        let state = bridge.shared.lock().unwrap();
        assert_eq!(
            state.next_skip, 4,
            "raw response count includes an exact-ID duplicate"
        );
        assert_eq!(state.catalog_raw.len(), 3);
        assert_eq!(state.previews.len(), 3);
        assert_eq!(catalog_source_identity(&state.previews[1]).addon_url, owner);
    }
    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .catalog_grouping_default = CatalogGroupingMode::Series;
    bridge.reproject_catalog_grouping_discover();
    assert_eq!(app.get_catalog().row_count(), 2);
    assert_eq!(
        app.get_discover_kb_idx(),
        0,
        "a source season follows its grouped parent"
    );
    assert!(app.get_catalog().row_data(0).unwrap().is_loaded);
    bridge.apply_catalog(6, vec![grouping_preview("stale", "tt99", 1, owner)], true);
    bridge.catalog_page_failed(6, true);
    assert_eq!(bridge.shared.lock().unwrap().next_skip, 4);
    bridge.catalog_page_failed(7, true);
    assert_eq!(bridge.shared.lock().unwrap().next_skip, 4);
    assert_eq!(
        bridge.shared.lock().unwrap().catalog_page.stop,
        PageStop::Failed
    );
    assert!(app.get_discover_pagination_paused());
    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .catalog_grouping_default = CatalogGroupingMode::Original;
    bridge.reproject_catalog_grouping_discover();
    assert_eq!(app.get_catalog().row_count(), 3);
    assert_eq!(bridge.shared.lock().unwrap().catalog_raw[1].id, "kitsu:2");
}

#[test]
fn failed_search_pages_preserve_retry_cursor() {
    let mut target = search_target("retry");
    target.next_skip = 40;
    let mut targets = vec![target];
    record_search_page_outcome(&mut targets, 0, None);
    assert_eq!(targets[0].next_skip, 40);
    assert!(!targets[0].exhausted);
    record_search_page_outcome(
        &mut targets,
        0,
        Some(vec![search_meta("retried", "Retried")]),
    );
    assert_eq!(targets[0].next_skip, 41);
    assert_eq!(targets[0].results.len(), 1);
    assert!(!targets[0].exhausted);
    record_search_page_outcome(&mut targets, 0, Some(Vec::new()));
    assert_eq!(targets[0].next_skip, 41);
    assert!(targets[0].exhausted);
    targets[0].supports_skip = false;
    targets[0].exhausted = false;
    record_search_page_outcome(&mut targets, 0, None);
    assert!(
        !targets[0].exhausted,
        "non-paginated first-page failures can retry"
    );
    record_search_page_outcome(&mut targets, 0, Some(vec![search_meta("single", "Single")]));
    assert!(targets[0].exhausted);
    assert_eq!(targets[0].results.len(), 2);
}

#[test]
fn debounced_search_preserves_a_space_until_the_next_word() {
    const CHILD: &str = "NOVA_TEST_SEARCH_SPACE_CHILD";
    let Ok(root) = std::env::var(CHILD) else {
        let root = std::env::temp_dir().join(format!("nova-search-space-{}", std::process::id()));
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::catalog::tests::debounced_search_preserves_a_space_until_the_next_word",
                "--nocapture",
            ])
            .env(CHILD, &root)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let root = PathBuf::from(root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    storage::init_at(&root);
    let app = AppWindow::new().unwrap();
    app.window().show().unwrap();
    let player = crate::player::Player::setup(&app);
    let downloads = DownloadCoordinator::new(root.join("downloads"));
    #[cfg(feature = "desktop")]
    let bridge = {
        Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        )
    };
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        downloads,
    );
    // Native picker callbacks can reselect the current row. Such events
    // must preserve the active filter and the page already loaded.
    {
        let mut state = bridge.shared.lock().unwrap();
        state.chosen_type = 0;
        state.chosen_catalog = 1;
        state.chosen_genre = "Drama".into();
        state.next_skip = 40;
        state.type_defs = vec![TypeDef {
            type_: "movie".into(),
            label: "Movies".into(),
            catalogs: vec![
                CatDef {
                    id: "first".into(),
                    addon_url: String::new(),
                    label: "First".into(),
                    addon_label: String::new(),
                    genre_options: vec![],
                    supports_skip: true,
                },
                CatDef {
                    id: "second".into(),
                    addon_url: String::new(),
                    label: "Second".into(),
                    addon_label: String::new(),
                    genre_options: vec!["Drama".into()],
                    supports_skip: true,
                },
            ],
        }];
    }
    bridge.pick_type("Movies");
    bridge.pick_catalog("Second");
    {
        let state = bridge.shared.lock().unwrap();
        assert_eq!(state.chosen_catalog, 1);
        assert_eq!(state.chosen_genre, "Drama");
        assert_eq!(state.next_skip, 40);
    }
    {
        // A genre stays with another catalog that has it, and goes with one
        // that does not.
        let mut state = bridge.shared.lock().unwrap();
        keep_offered_genre(&mut state);
        assert_eq!(state.chosen_genre, "Drama");
        state.chosen_catalog = 0;
        keep_offered_genre(&mut state);
        assert_eq!(state.chosen_genre, "");
        state.chosen_catalog = 1;
        state.chosen_genre = "Drama".into();
    }
    bridge.shared.lock().unwrap().next_skip = 0;
    bridge.shared.lock().unwrap().loading_more = true;
    bridge.catalog_gen.store(5, Ordering::Relaxed);
    bridge.load_more();
    assert_eq!(
        bridge.catalog_gen.load(Ordering::Relaxed),
        5,
        "page-zero retry must not duplicate an in-flight request"
    );
    bridge.shared.lock().unwrap().next_skip = 40;

    bridge.catalog_page_failed(4, true);
    assert!(bridge.shared.lock().unwrap().loading_more);
    bridge.catalog_page_failed(5, true);
    {
        let state = bridge.shared.lock().unwrap();
        assert!(!state.loading_more);
        assert!(!state.catalog_exhausted);
        assert_eq!(state.next_skip, 40);
    }
    for input in ["black ", "black clover"] {
        app.set_search_text(input.into());
        bridge.search_edited(input);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
        assert_eq!(app.get_search_text(), input);
        assert_eq!(bridge.shared.lock().unwrap().search, input.trim());
    }
}

fn refresh_test_addon(url: &str) -> Installed {
    Installed {
        url: url.into(),
        label: "Episodes".into(),
        enabled: true,
        configure_ok: None,
        available: true,
        generation: 1,
        manifest: serde_json::from_value(serde_json::json!({
            "id":"episodes", "name":"Episodes", "version":"1", "types":["series"],
            "resources":["meta"], "catalogs":[]
        }))
        .unwrap(),
    }
}

fn refresh_test_entry(state: &mut Shared, id: &str, watched_at: u64) {
    state.entries.push(
        serde_json::from_value(serde_json::json!({
            "id":id, "type_":"series", "name":id, "description":"Already cached"
        }))
        .unwrap(),
    );
    let episode_id = format!("{id}:2:1");
    state.progress.insert(
        progress_map_key(id, &episode_id),
        EpisodeProgress {
            series_id: id.into(),
            episode_id,
            watched: true,
            updated_at_secs: watched_at,
            ..Default::default()
        },
    );
}

#[test]
fn saved_episode_refresh_bounds_work_rotates_and_prioritizes_overdue_active_shows() {
    let mut state = Shared::default();
    state
        .installed
        .push(refresh_test_addon("https://episodes.invalid"));
    let now = std::time::Instant::now();
    let wall = 100 * 24 * 3600;
    refresh_test_entry(&mut state, "active", wall);
    for index in 0..500 {
        refresh_test_entry(&mut state, &format!("old-{index:03}"), 1);
    }
    let first = reserve_saved_episode_refresh(&mut state, 1, now, wall);
    assert_eq!(first.len(), 4);
    assert_eq!(first[0].id, "active");
    assert_eq!(first[0].interval, SAVED_EPISODE_RECENT_INTERVAL);
    assert_eq!(first[1].interval, SAVED_EPISODE_OLD_INTERVAL);
    assert!(
        reserve_saved_episode_refresh(&mut state, 2, now + Duration::from_secs(3600), wall)
            .is_empty(),
        "pending work coalesces even across inventory revisions"
    );
    for job in &first {
        state
            .metadata_prefetch
            .get_mut(&(job.type_.clone(), job.id.clone()))
            .unwrap()
            .retry_at = Some(now + job.interval);
    }
    assert!(
        reserve_saved_episode_refresh(&mut state, 1, now + Duration::from_secs(299), wall)
            .is_empty()
    );
    let second =
        reserve_saved_episode_refresh(&mut state, 1, now + SAVED_EPISODE_BATCH_INTERVAL, wall);
    assert_eq!(second.len(), 4);
    assert!(
        second
            .iter()
            .all(|job| first.iter().all(|old| old.id != job.id))
    );
    for job in &second {
        state
            .metadata_prefetch
            .get_mut(&(job.type_.clone(), job.id.clone()))
            .unwrap()
            .retry_at = Some(now + job.interval);
    }
    let third =
        reserve_saved_episode_refresh(&mut state, 1, now + SAVED_EPISODE_RECENT_INTERVAL, wall);
    assert_eq!(third.len(), 4);
    assert_eq!(
        third[0].id, "active",
        "hundreds of unvisited old titles cannot starve an overdue active show"
    );
    assert!(
        third.iter().skip(1).all(|job| first
            .iter()
            .chain(second.iter())
            .all(|old| old.id != job.id)),
        "old titles still get their fair share"
    );
}

#[test]
#[cfg(feature = "desktop")]
fn saved_episode_refresh_discovers_home_without_detail_and_rejects_stale_responses() {
    const ROOT: &str = "NOVA_SAVED_EPISODE_REFRESH_TEST";
    let Ok(root) = std::env::var(ROOT) else {
        let base = std::env::temp_dir().join(format!(
            "nova-episode-refresh-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for mode in [
            "success",
            "source",
            "removed",
            "profile",
            "empty",
            "superseded",
        ] {
            let root = base.join(mode);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .env(ROOT, &root).env("NOVA_EPISODE_REFRESH_MODE", mode)
                    .env("XDG_CACHE_HOME", root.join("cache"))
                    .args(["--exact", "app::catalog::tests::saved_episode_refresh_discovers_home_without_detail_and_rejects_stale_responses", "--nocapture"])
                    .output().unwrap();
            assert!(
                output.status.success(),
                "{mode}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        fs::remove_dir_all(base).unwrap();
        return;
    };
    use std::io::{Read, Write};
    let mode = std::env::var("NOVA_EPISODE_REFRESH_MODE").unwrap();
    let root = PathBuf::from(root);
    storage::init_at(&root);
    if mode == "profile" {
        profiles::initialize().unwrap();
    }
    i_slint_backend_testing::init_integration_test_with_system_time();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (seen, ready, stop) = (received.clone(), release.clone(), done.clone());
    let server_mode = mode.clone();
    let server = thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            let (mut socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 4096];
            let len = socket.read(&mut request).unwrap();
            assert!(
                String::from_utf8_lossy(&request[..len]).contains("/meta/series/refresh-show.json")
            );
            seen.fetch_add(1, Ordering::Release);
            while !ready.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
            let videos = if server_mode == "empty" {
                serde_json::json!([])
            } else {
                serde_json::json!([
                    {"id":"refresh-show:1:1","season":1,"episode":1,"released":"2020-01-01"},
                    {"id":"refresh-show:2:1","season":2,"episode":1,"released":"2020-02-01"},
                    {"id":"refresh-show:2:2","season":2,"episode":2,"released":"2020-02-08"}
                ])
            };
            let body = serde_json::to_vec(&serde_json::json!({"meta":{"id":"refresh-show","type":"series","name":"Show","videos":videos}})).unwrap();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            socket.write_all(&body).unwrap();
        }
    });
    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    app.set_show_home(true);
    let player = crate::player::Player::setup(&app);
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        DownloadCoordinator::new(root.join("downloads")),
    );
    let cached: Vec<Video> = serde_json::from_value(serde_json::json!([
            {"id":"refresh-show:1:1","season":1,"episode":1,"released":"2020-01-01","thumbnail":"https://known.invalid/one.jpg"},
            {"id":"refresh-show:2:1","season":2,"episode":1,"released":"2020-02-01","thumbnail":"https://known.invalid/two.jpg"}
        ])).unwrap();
    // The fixture has complete cached artwork as well as episode data.
    // Otherwise Home's independent Watch history poster-repair path also
    // requests meta, obscuring the refresh scheduler's coalescing check.
    let poster = "https://known.invalid/poster.jpg";
    for url in [
        poster,
        "https://known.invalid/one.jpg",
        "https://known.invalid/two.jpg",
    ] {
        decoded_cache_insert(
            &sized_cache_key(url, Some(DISPLAY_POSTER_SIDE)),
            SharedPixelBuffer::<Rgba8Pixel>::new(1, 1),
        );
    }
    write_episodes_cache_for("series", "refresh-show", &cached);
    write_meta_header_for(
        "series",
        "refresh-show",
        &MetaHeader {
            description: "Cached text".into(),
            poster_url: poster.into(),
            ..Default::default()
        },
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        state.installed.push(refresh_test_addon(&url));
        refresh_test_entry(&mut state, "refresh-show", now_secs());
        state.entries[0].poster_url = poster.into();
        state.progress.insert(
            progress_map_key("refresh-show", "refresh-show:1:1"),
            EpisodeProgress {
                series_id: "refresh-show".into(),
                episode_id: "refresh-show:1:1".into(),
                watched: true,
                updated_at_secs: now_secs().saturating_sub(1),
                ..Default::default()
            },
        );
        write_progress_map(&state.progress);
    }
    bridge.persist_library();
    persistence::flush().unwrap();
    bridge.migrate_viewing_activity();
    bridge.rebuild_continue_list();
    bridge.apply_home_to_ui();
    assert_eq!(app.get_home_new_episodes().row_count(), 0);
    assert!(bridge.shared.lock().unwrap().artwork_recovery.is_empty());
    bridge.prefetch_library_meta();
    assert!(
        bridge.shared.lock().unwrap().metadata_prefetch.is_empty(),
        "the old populated-cache prefetch skips this title"
    );
    remote_playback::playback_foreground(false);
    bridge.refresh_saved_episode_metadata();
    assert!(
        bridge.shared.lock().unwrap().metadata_prefetch.is_empty(),
        "background apps do not refresh"
    );
    remote_playback::playback_foreground(true);
    // A real Home revisit starts the refresh without opening Detail.
    bridge.show_home_page();
    bridge.refresh_saved_episode_metadata();
    let weak = app.as_weak();
    let check = bridge.clone();
    let seen = received.clone();
    let ready = release.clone();
    let mode_check = mode.clone();
    let changed = Rc::new(std::cell::Cell::new(None::<std::time::Instant>));
    let started = std::time::Instant::now();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(20),
        move || {
            let app = weak.upgrade().unwrap();
            if seen.load(Ordering::Acquire) > 0 && changed.get().is_none() {
                match mode_check.as_str() {
                    "source" => check.shared.lock().unwrap().installed[0].generation += 1,
                    "removed" => check.shared.lock().unwrap().entries.clear(),
                    "profile" => {
                        let id = profiles::create("Other").unwrap();
                        let prepared = profiles::prepare_activation(&id).unwrap();
                        let session = check.sessions.prepare(&id, Shared::default());
                        check.sessions.publish(session.clone());
                        profiles::commit_session(prepared, &session);
                    }
                    "superseded" => {
                        let mut newer = read_episodes_cache_for("series", "refresh-show").unwrap();
                        for episode in [2, 3] {
                            newer.push(Video {
                                id: format!("refresh-show:2:{episode}"),
                                season: Some(2),
                                episode: Some(episode),
                                ..Default::default()
                            });
                        }
                        write_episodes_cache_for("series", "refresh-show", &newer);
                    }
                    _ => {}
                }
                changed.set(Some(std::time::Instant::now()));
                ready.store(true, Ordering::Release);
            }
            let complete = if mode_check == "success" {
                app.get_home_new_episodes().row_count() == 1
            } else {
                changed
                    .get()
                    .is_some_and(|at| at.elapsed() > Duration::from_secs(1))
            };
            if complete || started.elapsed() > Duration::from_secs(10) {
                slint::quit_event_loop().unwrap();
            }
        },
    );
    slint::run_event_loop().unwrap();
    done.store(true, Ordering::Release);
    release.store(true, Ordering::Release);
    server.join().unwrap();
    assert_eq!(
        received.load(Ordering::Acquire),
        1,
        "revisits/ticks must coalesce"
    );
    assert!(!app.get_modal_visible());
    if mode == "success" {
        assert_eq!(
            app.get_home_new_episodes().row_count(),
            1,
            "fresh S2E2 must appear without opening Detail"
        );
        let videos = read_episodes_cache_for("series", "refresh-show").unwrap();
        assert_eq!(videos.len(), 3);
        for old in &cached {
            assert_eq!(
                videos.iter().find(|v| v.id == old.id).unwrap().thumbnail,
                old.thumbnail
            );
        }
        bridge.refresh_saved_episode_metadata();
        assert!(
            bridge
                .shared
                .lock()
                .unwrap()
                .metadata_prefetch
                .values()
                .all(|job| job.retry_at.is_some())
        );
    } else {
        assert_eq!(app.get_home_new_episodes().row_count(), 0);
        if mode != "profile" {
            assert_eq!(
                read_episodes_cache_for("series", "refresh-show")
                    .unwrap()
                    .len(),
                if mode == "superseded" { 4 } else { 2 },
                "invalid/empty refresh must preserve the cached inventory"
            );
            assert!(
                bridge
                    .shared
                    .lock()
                    .unwrap()
                    .metadata_prefetch
                    .values()
                    .all(|job| job.retry_at.is_some())
            );
        }
    }
}

#[test]
fn library_metadata_retries_follow_inventory_and_coalesce_pending_work() {
    let mut state = Shared::default();
    let now = std::time::Instant::now();
    assert!(reserve_metadata_prefetch(
        &mut state, "series", "saved", 1, now
    ));
    // Neither elapsed time nor a changed inventory may duplicate a job
    // which is already queued/fetching for this typed identity.
    assert!(!reserve_metadata_prefetch(
        &mut state,
        "series",
        "saved",
        1,
        now + Duration::from_secs(600)
    ));
    assert!(!reserve_metadata_prefetch(
        &mut state, "series", "saved", 2, now
    ));
    state
        .metadata_prefetch
        .get_mut(&("series".into(), "saved".into()))
        .unwrap()
        .retry_at = Some(now + Duration::from_secs(60));
    assert!(!reserve_metadata_prefetch(
        &mut state, "series", "saved", 1, now
    ));
    assert!(reserve_metadata_prefetch(
        &mut state, "series", "saved", 2, now
    ));
    state
        .metadata_prefetch
        .get_mut(&("series".into(), "saved".into()))
        .unwrap()
        .retry_at = Some(now + Duration::from_secs(60));
    assert!(reserve_metadata_prefetch(
        &mut state,
        "series",
        "saved",
        2,
        now + Duration::from_secs(60)
    ));
    assert!(reserve_metadata_prefetch(
        &mut state, "movie", "saved", 2, now
    ));
}

#[test]
fn search_poster_snapshot_keeps_only_matching_sparse_visible_identities() {
    let previews = vec![
        MetaPreview {
            id: "first".into(),
            type_: "movie".into(),
            poster: Some("/first.png".into()),
            ..Default::default()
        },
        MetaPreview {
            id: "stale".into(),
            type_: "series".into(),
            poster: Some("/old.png".into()),
            ..Default::default()
        },
        MetaPreview {
            id: "visible".into(),
            type_: "series".into(),
            poster: Some("/visible.png".into()),
            ..Default::default()
        },
    ];
    let fetch = vec![
        // Reused header artwork can differ from the URL in the retained
        // preview; matching the current row identity must still reload it.
        (0, "/reused.png".into()),
        (1, "/new.png".into()),
        (2, "/visible.png".into()),
        (9, "/out-of-bounds.png".into()),
    ];
    let row_ids = HashMap::from([
        (0, "first".into()),
        (1, "stale".into()),
        (2, "different-row".into()),
        (9, "missing".into()),
    ]);

    assert_eq!(
        visible_search_poster_identities(&previews, &fetch, &row_ids),
        HashMap::from([
            (0, ("movie".into(), "first".into())),
            (1, ("series".into(), "stale".into())),
        ])
    );
}

#[test]
fn search_pagination_stops_identical_and_reordered_pages_after_two_requests() {
    for reverse in [false, true] {
        let mut targets = vec![search_target("repeating")];
        let page: Vec<_> = (0..100)
            .map(|index| search_meta(&format!("opaque-{index}"), "First metadata"))
            .collect();
        record_search_source_page(&mut targets, 0, page.clone());
        assert!(!targets[0].exhausted);
        let mut repeat = page;
        if reverse {
            repeat.reverse();
        }
        for meta in &mut repeat {
            meta.name = "Changed duplicate".into();
        }
        record_search_source_page(&mut targets, 0, repeat);
        assert_eq!(
            targets[0].next_skip, 200,
            "raw provider cursor includes repeated rows"
        );
        assert_eq!(targets[0].results.len(), 100);
        assert!(
            targets[0]
                .results
                .iter()
                .all(|meta| meta.name == "First metadata")
        );
        assert!(targets[0].exhausted);
        assert_eq!(
            targets.iter().filter(|target| !target.exhausted).count(),
            0,
            "a third request is ineligible"
        );
    }
}

#[test]
fn search_pagination_retains_first_metadata_and_advances_raw_overlap_cursor() {
    let mut targets = vec![search_target("overlap")];
    record_search_source_page(
        &mut targets,
        0,
        vec![
            search_meta("a", "First a"),
            search_meta("a", "Duplicate a"),
            search_meta("b", "First b"),
        ],
    );
    assert_eq!(targets[0].results.len(), 2);
    assert_eq!(targets[0].next_skip, 3);
    record_search_source_page(
        &mut targets,
        0,
        vec![
            search_meta("b", "New b"),
            search_meta("c", "First c"),
            search_meta("c", "Duplicate c"),
        ],
    );
    assert_eq!(targets[0].next_skip, 6);
    assert!(!targets[0].exhausted);
    assert_eq!(
        targets[0]
            .results
            .iter()
            .map(|meta| meta.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert_eq!(
        targets[0]
            .results
            .iter()
            .map(|meta| meta.name.as_str())
            .collect::<Vec<_>>(),
        ["First a", "First b", "First c"]
    );
    // This subset never occurred as a page, but has no new identities.
    record_search_source_page(
        &mut targets,
        0,
        vec![search_meta("a", "Again"), search_meta("c", "Again")],
    );
    assert_eq!(targets[0].next_skip, 8);
    assert_eq!(targets[0].results.len(), 3);
    assert!(targets[0].exhausted);
}

#[test]
fn search_pagination_tracks_each_catalogue_and_addon_owner_independently() {
    let mut targets = vec![
        search_target("first"),
        search_target("same-addon-other-catalogue"),
        search_target("different-addon"),
    ];
    targets[1].addon_url = targets[0].addon_url.clone();
    for index in 0..targets.len() {
        record_search_source_page(
            &mut targets,
            index,
            vec![search_meta("local-42", "First title")],
        );
    }
    // The two catalogues share an addon-native identity; the other owner
    // retains its own opaque title even when its ID and name are equal.
    assert_eq!(unique_search_results(&targets).len(), 2);
    record_search_source_page(&mut targets, 0, vec![search_meta("local-42", "Repeated")]);
    assert!(targets[0].exhausted);
    for index in [1, 2] {
        assert!(!targets[index].exhausted);
        record_search_source_page(
            &mut targets,
            index,
            vec![search_meta("new-local", "New title")],
        );
        assert_eq!(targets[index].results.len(), 2);
        assert!(!targets[index].exhausted);
    }
    assert_eq!(unique_search_results(&targets).len(), 4);
    record_search_source_page(&mut targets, 1, Vec::new());
    assert!(targets[1].exhausted);
    assert!(!targets[2].exhausted);
}

#[test]
fn search_pagination_empty_single_page_and_failure_keep_terminal_semantics() {
    let mut targets = vec![
        search_target("empty"),
        search_target("single"),
        search_target("retry"),
    ];
    record_search_page_outcome(&mut targets, 0, Some(Vec::new()));
    assert!(targets[0].exhausted);
    assert_eq!(targets[0].next_skip, 0);
    targets[1].supports_skip = false;
    record_search_page_outcome(
        &mut targets,
        1,
        Some(vec![
            search_meta("a", "First"),
            search_meta("a", "Duplicate"),
        ]),
    );
    assert!(targets[1].exhausted);
    assert_eq!(targets[1].results.len(), 1);
    assert_eq!(targets[1].next_skip, 0);
    record_search_source_page(&mut targets, 2, vec![search_meta("a", "First")]);
    record_search_page_outcome(&mut targets, 2, None);
    assert!(!targets[2].exhausted);
    assert_eq!(targets[2].next_skip, 1);
    record_search_page_outcome(&mut targets, 2, Some(vec![search_meta("b", "Retry")]));
    assert!(!targets[2].exhausted);
    assert_eq!(targets[2].next_skip, 2);
    assert_eq!(targets[2].results.len(), 2);
}

#[test]
fn search_pagination_cursor_saturates_without_discarding_new_rows() {
    let mut targets = vec![search_target("overflow")];
    targets[0].next_skip = usize::MAX - 1;
    record_search_source_page(
        &mut targets,
        0,
        vec![search_meta("a", "A"), search_meta("b", "B")],
    );
    assert_eq!(targets[0].next_skip, usize::MAX);
    assert_eq!(targets[0].results.len(), 2);
    assert!(!targets[0].exhausted);
}

fn search_target(id: &str) -> SearchTarget {
    SearchTarget {
        addon_url: format!("https://{id}.example/manifest.json"),
        type_: "movie".into(),
        catalog_id: id.into(),
        genre_options: Vec::new(),
        genre: String::new(),
        supports_skip: true,
        next_skip: 0,
        exhausted: false,
        page_fingerprints: HashSet::new(),
        results: Arc::default(),
    }
}

#[test]
fn discover_reuses_detail_and_library_artwork_without_erasing_native_previews() {
    let mut meta = MetaPreview {
        id: "provider:show".into(),
        type_: "series".into(),
        poster: Some("https://images.example/catalog.jpg".into()),
        ..Default::default()
    };
    let entry: LibraryEntry = serde_json::from_value(serde_json::json!({
            "id":"provider:show", "type_":"series", "name":"Saved", "poster_url":"https://images.example/library.jpg"
        })).unwrap();
    reuse_discover_poster(&mut meta, None, std::slice::from_ref(&entry));
    assert_eq!(
        meta.poster.as_deref(),
        Some("https://images.example/library.jpg")
    );
    let header = MetaHeader {
        poster_url: "https://images.example/detail.jpg".into(),
        ..Default::default()
    };
    reuse_discover_poster(
        &mut meta,
        Some(&header.poster_url),
        std::slice::from_ref(&entry),
    );
    assert_eq!(
        meta.poster.as_deref(),
        Some("https://images.example/detail.jpg")
    );
    meta.poster = None;
    reuse_discover_poster(&mut meta, Some(&header.poster_url), &[]);
    assert_eq!(
        meta.poster.as_deref(),
        Some("https://images.example/detail.jpg")
    );
    meta.type_ = "movie".into();
    meta.poster = Some("https://images.example/native.jpg".into());
    reuse_discover_poster(&mut meta, Some(""), &[entry]);
    assert_eq!(
        meta.poster.as_deref(),
        Some("https://images.example/native.jpg")
    );
}

fn search_meta(id: &str, title: &str) -> MetaPreview {
    MetaPreview {
        id: id.into(),
        type_: "movie".into(),
        name: title.into(),
        ..Default::default()
    }
}

fn extra(name: &str, options: &[&str]) -> addons::CatalogExtra {
    addons::CatalogExtra {
        name: name.into(),
        options: options.iter().map(|option| (*option).into()).collect(),
        is_required: false,
        options_required: false,
        extra: Default::default(),
    }
}

fn catalog(type_: &str, id: &str, extras: Vec<addons::CatalogExtra>) -> addons::Catalog {
    addons::Catalog {
        type_: type_.into(),
        id: id.into(),
        name: id.into(),
        extra: extras,
        genres: vec!["Drama".into(), "Comedy".into()],
        extra_fields: Default::default(),
    }
}

fn installed(enabled: bool, catalogs: Vec<addons::Catalog>) -> Installed {
    Installed {
        available: true,
        generation: 0,
        url: "https://catalog.example".into(),
        label: "Catalog addon".into(),
        enabled,
        configure_ok: None,
        manifest: Manifest {
            id: "catalog.example".into(),
            version: "1.0.0".into(),
            name: "Catalog addon".into(),
            description: None,
            resources: vec![],
            types: vec!["movie".into(), "series".into()],
            catalogs,
            id_prefixes: vec![],
            logo: None,
            background: None,
            extra: Default::default(),
        },
    }
}

fn browse_inventory() -> Vec<Installed> {
    let mut required_search = extra("search", &[]);
    required_search.is_required = true;
    let mut addons = vec![
        installed(true, vec![]),
        installed(
            true,
            vec![catalog("series", "required", vec![required_search.clone()])],
        ),
        installed(
            true,
            vec![
                catalog("series", "mixed-required", vec![required_search]),
                catalog("movie", "optional", vec![extra("search", &[])]),
            ],
        ),
        installed(false, vec![catalog("series", "disabled", vec![])]),
        installed(true, vec![catalog("movie", "browse", vec![])]),
        installed(true, vec![catalog("series", "misdeclared", vec![])]),
    ];
    for (index, (addon, label)) in addons
        .iter_mut()
        .zip([
            "Streams",
            "Search only",
            "Optional search",
            "Disabled",
            "Browse",
            "Metadata",
        ])
        .enumerate()
    {
        addon.url = format!("http://127.0.0.1:1/{index}");
        addon.label = label.into();
    }
    addons[0].manifest.resources = vec![addons::Resource::Plain("stream".into())];
    addons[5].manifest.resources = vec![addons::Resource::Plain("meta".into())];
    addons
}

#[test]
fn merged_catalogs_with_equal_names_stay_individually_selectable() {
    let mut top = catalog("series", "top", vec![]);
    top.name = "Popular".into();
    let mut rated = catalog("series", "imdbRating", vec![]);
    rated.name = "Popular".into();
    let mut first = installed(true, vec![top, rated]);
    first.url = "http://127.0.0.1:1/a".into();
    // A second install with the same label and catalog.
    let mut twin_cat = catalog("series", "top", vec![]);
    twin_cat.name = "Popular".into();
    let mut twin = installed(true, vec![twin_cat]);
    twin.url = "http://127.0.0.1:1/b".into();
    let merged = build_merged_type_defs(&[first, twin]);
    let labels: Vec<_> = merged[0].catalogs.iter().map(|c| c.label.clone()).collect();
    let unique: std::collections::HashSet<_> = labels.iter().collect();
    assert_eq!(unique.len(), labels.len(), "{labels:?}");
    assert!(labels.contains(&"Catalog addon — Popular (imdbRating)".to_string()));
}

#[test]
fn discover_browse_inventory_excludes_non_browsable_sources_but_preserves_search() {
    let addons = browse_inventory();
    assert_eq!(discover_addon_indices(&addons), [2, 4]);
    let merged = build_merged_type_defs(&addons);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].type_, "movie");
    assert_eq!(
        merged[0]
            .catalogs
            .iter()
            .map(|cat| cat.id.as_str())
            .collect::<Vec<_>>(),
        ["optional", "browse"]
    );
    assert!(build_type_defs(&addons[1].manifest, "Search only", &addons[1].url).is_empty());
    assert!(build_type_defs(&addons[5].manifest, "Metadata", &addons[5].url).is_empty());
    let single = build_type_defs(&addons[2].manifest, "Optional search", &addons[2].url);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].catalogs[0].id, "optional");
    assert_eq!(
        build_search_targets(&addons)
            .iter()
            .map(|target| target.catalog_id.as_str())
            .collect::<Vec<_>>(),
        ["required", "mixed-required", "optional"]
    );
    let mut genre = extra("genre", &["Drama"]);
    genre.is_required = true;
    assert!(
        !build_type_defs(
            &installed(true, vec![catalog("movie", "genre", vec![genre])]).manifest,
            "Genres",
            "https://example.invalid"
        )
        .is_empty(),
        "a selectable required genre still permits browsing"
    );
}

#[test]
fn discover_addon_picker_refresh_and_language_keep_browse_indices_and_search_only_sources() {
    const CHILD: &str = "NOVA_TEST_BROWSE_PICKER_CHILD";
    let Ok(root) = std::env::var(CHILD) else {
        let root = std::env::temp_dir().join(format!("nova-browse-picker-{}", std::process::id()));
        let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "app::catalog::tests::discover_addon_picker_refresh_and_language_keep_browse_indices_and_search_only_sources", "--nocapture"])
                .env(CHILD, &root).output().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let root = PathBuf::from(root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    storage::init_at(&root);
    let app = AppWindow::new().unwrap();
    app.window().show().unwrap();
    let player = crate::player::Player::setup(&app);
    let downloads = DownloadCoordinator::new(root.join("downloads"));
    #[cfg(feature = "desktop")]
    let bridge = {
        Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        )
    };
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        downloads,
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        state.installed = browse_inventory();
        state.chosen_addon = 2;
        // Skip unrelated Home fetches while testing picker publication.
        state.loading_addons = true;
    }
    let names = || {
        app.get_addon_names()
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    bridge.refresh_all(false);
    assert_eq!(names(), ["All addons", "Optional search", "Browse"]);
    assert_eq!(
        app.get_addon_combo_idx(),
        1,
        "picker index differs from installed index"
    );
    bridge.refresh_addon_picker_language_text();
    assert_eq!(names(), ["All addons", "Optional search", "Browse"]);
    assert_eq!(app.get_addon_combo_idx(), 1);
    assert!(
        app.get_search_addon_names()
            .iter()
            .any(|name| name == "Search only")
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        state.chosen_addon = 5;
    }
    bridge.refresh_all(false);
    assert_eq!(bridge.shared.lock().unwrap().chosen_addon, usize::MAX);
    assert_eq!(app.get_addon_combo_idx(), 0);
    assert_eq!(app.get_catalog_names().row_count(), 2);
    {
        let mut state = bridge.shared.lock().unwrap();
        state.installed[2].manifest.catalogs.clear();
        state.installed[4].enabled = false;
        state.chosen_addon = 2;
    }
    bridge.refresh_all(false);
    assert!(names().is_empty());
    assert_eq!(app.get_addon_combo_idx(), -1);
    assert_eq!(app.get_type_names().row_count(), 0);
    assert!(
        app.get_searchable(),
        "search-only catalogs remain usable with no browse sources"
    );
    bridge.refresh_addon_picker_language_text();
    bridge.refresh_catalog_language_text();
    assert!(names().is_empty());
    assert!(
        app.get_searchable(),
        "language refresh must preserve search-only support"
    );
    bridge.pick_addon("Search only");
    assert_eq!(
        bridge.shared.lock().unwrap().chosen_addon,
        usize::MAX,
        "stale callbacks cannot select a hidden browse source"
    );
}

#[test]
fn global_search_targets_only_enabled_catalogs_with_search() {
    let addons = vec![
        installed(
            true,
            vec![
                catalog(
                    "movie",
                    "searchable",
                    vec![extra("search", &[]), extra("skip", &[])],
                ),
                catalog("series", "browse-only", vec![extra("skip", &[])]),
            ],
        ),
        installed(
            false,
            vec![catalog("series", "disabled", vec![extra("search", &[])])],
        ),
    ];

    let targets = build_search_targets(&addons);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].type_, "movie");
    assert_eq!(targets[0].catalog_id, "searchable");
    assert!(targets[0].supports_skip);
}

#[test]
fn genre_filter_uses_declared_genre_options_only() {
    let declared = catalog(
        "movie",
        "genres",
        vec![extra("genre", &["Action", "Comedy"]), extra("skip", &[])],
    );
    assert_eq!(catalog_genres(&declared), ["Action", "Comedy"]);

    let no_genre_extra = catalog("movie", "not-filterable", vec![extra("skip", &[])]);
    assert!(catalog_genres(&no_genre_extra).is_empty());
}

#[test]
fn short_edits_keep_an_open_search_view_mounted() {
    assert!(search_results_open_after_edit("a", true));
    assert!(search_results_open_after_edit("", true));
    assert!(!search_results_open_after_edit("a", false));
    assert!(search_results_open_after_edit("ab", false));
}

#[test]
fn search_relevance_prefers_exact_prefix_and_typo_matches() {
    let exact = search_match_score("STAR wars", "Star Wars", None);
    let prefix = search_match_score("star war", "Star Wars", None);
    let typo = search_match_score("satr wars", "Star Wars", None);
    let unrelated = search_match_score("satr wars", "Star Trek", None);

    assert!(exact > prefix);
    assert!(prefix > typo);
    assert!(typo > unrelated);
}

#[test]
fn search_relevance_handles_word_order_spacing_accents_and_weak_partials() {
    let reordered = search_match_score("wars star", "Star Wars", None);
    let spacing = search_match_score("spiderman", "Spider Man", None);
    let accent = search_match_score("Amelie", "Amélie", None);
    let weak_partial = search_match_score("star wars", "Star Trek", None);
    let typo = search_match_score("satr wars", "Star Wars", None);

    assert!(reordered > typo);
    assert!(spacing > typo);
    assert_eq!(accent, 1_000_000);
    assert!(typo > weak_partial);
    assert_eq!(weak_partial, 0);
}

#[test]
fn search_relevance_uses_year_but_does_not_fuzzy_match_numeric_tokens() {
    let exact_year = search_match_score("Movie 2020", "Movie", Some("2020"));
    let nearby_year = search_match_score("Movie 2021", "Movie", Some("2020"));
    assert!(exact_year > nearby_year);
}

#[test]
fn partial_search_results_are_retained_and_stably_deduplicated() {
    let mut targets = vec![search_target("first"), search_target("second")];

    // The second source responds first. Its unique result is immediately
    // visible even though the earlier source has not returned yet.
    record_search_source_page(
        &mut targets,
        1,
        vec![
            search_meta("tt1234567", "Common duplicate"),
            search_meta("second", "Common"),
        ],
    );
    let first_delivery = unique_search_results(&targets);
    assert_eq!(
        first_delivery
            .iter()
            .map(|meta| meta.id.as_str())
            .collect::<Vec<_>>(),
        ["tt1234567", "second"]
    );

    // The preferred source arrives later. Its metadata wins the duplicate,
    // while both previously and newly delivered unique items remain.
    record_search_source_page(
        &mut targets,
        0,
        vec![
            search_meta("tt1234567", "Common"),
            search_meta("first", "Common"),
        ],
    );
    let complete = ranked_search_results("Common", &targets);
    assert_eq!(
        complete
            .iter()
            .map(|meta| meta.id.as_str())
            .collect::<Vec<_>>(),
        ["tt1234567", "first", "second"]
    );
    let unique = unique_search_results(&targets);
    assert_eq!(unique.len(), 3);
    assert_eq!(unique[0].title(), "Common");
    assert_eq!(targets[0].next_skip, 2);
}

#[test]
fn search_history_restores_context_and_cascades_without_unrelated_sources() {
    let source = installed(
        true,
        vec![
            catalog(
                "movie",
                "saved",
                vec![extra("search", &[]), extra("genre", &["Drama"])],
            ),
            catalog("series", "other", vec![extra("search", &[])]),
        ],
    );
    let context = SearchHistoryContext {
        catalog: Some((source.url.clone(), "movie".into(), "saved".into())),
        genre: "Drama".into(),
        ..Default::default()
    };
    let exact = restore_search_context(&context, std::slice::from_ref(&source));
    assert!(exact.catalog.is_some());
    assert_eq!(exact.genre, "Drama");
    let mut changed = source.clone();
    changed.manifest.catalogs[0].id = "replacement".into();
    let fallback = restore_search_context(&context, std::slice::from_ref(&changed));
    assert_eq!(fallback.addon_url, source.url);
    assert_eq!(fallback.type_, "movie");
    assert!(fallback.catalog.is_none());
    assert_eq!(fallback.genre, "Drama");
    changed.manifest.catalogs.remove(0);
    let stale_type = restore_search_context(&context, std::slice::from_ref(&changed));
    assert_eq!(stale_type.addon_url, source.url);
    assert!(stale_type.type_.is_empty());
    let stale_genre = SearchHistoryContext {
        genre: "Unknown genre".into(),
        ..context.clone()
    };
    assert!(
        restore_search_context(&stale_genre, std::slice::from_ref(&source))
            .genre
            .is_empty()
    );
    for available in [false, true] {
        changed.available = available;
        changed.enabled = !available;
        assert!(
            restore_search_context(&context, std::slice::from_ref(&changed))
                == SearchFilters::default()
        );
    }
    let mut unrelated = source.clone();
    unrelated.url = "https://unrelated.example".into();
    assert!(restore_search_context(&context, &[unrelated]) == SearchFilters::default());
    assert!(restore_search_context(&context, &[]) == SearchFilters::default());
}

#[test]
fn search_history_loads_legacy_on_missing_or_malformed_v2_but_respects_clear() {
    let legacy =
        || serde_json::from_str::<Vec<String>>(r#"["Dune","Star Wars","dune","a"]"#).unwrap();
    for current in [
        None,
        serde_json::from_str::<Vec<SearchHistoryEntry>>(r#"[{"query":4}]"#).ok(),
    ] {
        let loaded = normalize_search_history(current, legacy);
        assert_eq!(
            loaded
                .iter()
                .map(|entry| entry.query.as_str())
                .collect::<Vec<_>>(),
            ["Dune", "Star Wars"]
        );
        assert!(
            loaded
                .iter()
                .all(|entry| entry.context == SearchHistoryContext::default())
        );
    }
    assert!(normalize_search_history(Some(Vec::new()), legacy).is_empty());
}

#[test]
fn search_history_context_dedup_and_legacy_json_are_safe() {
    let global = SearchFilters::default();
    let scoped = SearchFilters {
        addon_url: "https://catalog.example".into(),
        genre: "Drama".into(),
        ..Default::default()
    };
    let mut history = Vec::new();
    remember_search_entry(&mut history, SearchHistoryEntry::new("Dune", &global, &[]));
    remember_search_entry(&mut history, SearchHistoryEntry::new("Dune", &scoped, &[]));
    assert_eq!(history.len(), 2);
    remember_search_entry(
        &mut history,
        SearchHistoryEntry::new(" dune ", &scoped, &[]),
    );
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].query, "dune");
    let encoded = serde_json::to_string(&history).unwrap();
    let decoded: Vec<SearchHistoryEntry> = serde_json::from_str(&encoded).unwrap();
    assert!(decoded[0].context == history[0].context);
    let legacy: Vec<String> = serde_json::from_str(r#"["Dune","Star Wars"]"#).unwrap();
    let migrated: Vec<_> = legacy
        .iter()
        .map(|query| SearchHistoryEntry::new(query, &global, &[]))
        .collect();
    assert!(
        migrated
            .iter()
            .all(|entry| entry.context == SearchHistoryContext::default())
    );
    let old_object: SearchHistoryEntry = serde_json::from_str(r#"{"query":"Dune"}"#).unwrap();
    assert!(old_object.context == SearchHistoryContext::default());
}

#[test]
fn search_history_is_recent_first_unique_and_bounded() {
    fn remember_search_query(history: &mut Vec<String>, query: &str) {
        let mut entries: Vec<_> = history
            .iter()
            .map(|query| SearchHistoryEntry::new(query, &SearchFilters::default(), &[]))
            .collect();
        remember_search_entry(
            &mut entries,
            SearchHistoryEntry::new(query, &SearchFilters::default(), &[]),
        );
        *history = entries.into_iter().map(|entry| entry.query).collect();
    }
    let mut history = Vec::new();
    remember_search_query(&mut history, "Star Wars");
    remember_search_query(&mut history, "Dune");
    remember_search_query(&mut history, "  star wars  ");
    assert_eq!(history, ["star wars", "Dune"]);
    remember_search_query(&mut history, "a");
    remember_search_query(&mut history, "");
    remember_search_query(&mut history, &"x".repeat(257));
    assert_eq!(history.len(), 2);
    for index in 0..30 {
        remember_search_query(&mut history, &format!("Movie {index}"));
    }
    assert_eq!(history.len(), 20);
    assert_eq!(history.first().unwrap(), "Movie 29");
    assert_eq!(history.last().unwrap(), "Movie 10");
}

#[test]
fn catalog_display_prefix_is_optional_without_changing_identity() {
    let mut cat = CatDef {
        id: "popular".into(),
        addon_url: "https://example.invalid".into(),
        label: "Addon A — Popular".into(),
        addon_label: "Addon A".into(),
        supports_skip: true,
        genre_options: vec![],
    };
    assert_eq!(catalog_display_label(&cat, false), "Addon A — Popular");
    assert_eq!(catalog_display_label(&cat, true), "Popular");
    assert_eq!(cat.label, "Addon A — Popular");
    let original_key = cat.label.clone();
    cat.addon_label = "Addon B".into();
    cat.label = "Addon B — Popular".into();
    assert_eq!(catalog_display_label(&cat, true), "Popular");
    assert_ne!(cat.label, original_key);
    cat.label = "Popular (popular)".into();
    assert_eq!(catalog_display_label(&cat, true), "Popular (popular)");
}
