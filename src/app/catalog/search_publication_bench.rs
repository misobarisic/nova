use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);
static COUNTING: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static ALLOCATION_SCOPE: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<AllocationSample> = const { Cell::new(AllocationSample::empty()) };
    static CURRENT: RefCell<Option<Active>> = const { RefCell::new(None) };
    static SAMPLES: RefCell<Vec<Sample>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(super) struct AllocationSample {
    allocations: u64,
    reallocations: u64,
    deallocations: u64,
    requested_bytes: u64,
}
impl AllocationSample {
    const fn empty() -> Self {
        Self {
            allocations: 0,
            reallocations: 0,
            deallocations: 0,
            requested_bytes: 0,
        }
    }
}

// The library test executable otherwise uses System. This test-only wrapper
// delegates unchanged; counting is scoped to the callback's UI thread, and
// no benchmark TLS/counters are touched during ordinary test allocations.
struct MeasuredSystem;
#[global_allocator]
static ALLOCATOR: MeasuredSystem = MeasuredSystem;
fn allocation(kind: u8, size: usize) {
    if COUNTING.load(Ordering::Relaxed) == 0 {
        return;
    }
    let _ = ALLOCATION_SCOPE.try_with(|scope| {
        if scope.get() {
            let _ = ALLOCATIONS.try_with(|value| {
                let mut sample = value.get();
                match kind {
                    0 => sample.allocations += 1,
                    1 => sample.reallocations += 1,
                    _ => sample.deallocations += 1,
                }
                if kind != 2 {
                    sample.requested_bytes += size as u64;
                }
                value.set(sample);
            });
        }
    });
}
// SAFETY: every call is forwarded unchanged to the system allocator; only
// counters are added.
unsafe impl GlobalAlloc for MeasuredSystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's GlobalAlloc promises are passed straight on.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            allocation(0, layout.size());
        }
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's GlobalAlloc promises are passed straight on.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            allocation(0, layout.size());
        }
        ptr
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's GlobalAlloc promises are passed straight on.
        let result = unsafe { System.realloc(ptr, layout, size) };
        if !result.is_null() {
            allocation(1, size);
        }
        result
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        allocation(2, 0);
        // SAFETY: the caller's GlobalAlloc promises are passed straight on.
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[derive(Clone, Default, serde::Serialize)]
struct Sample {
    callback_ns: u64,
    ingress_ns: u64,
    ingress_shared_wait_ns: u64,
    ingress_shared_hold_ns: u64,
    ingress_allocator: AllocationSample,
    worker_preparation_ns: u64,
    worker_header_reads: u64,
    worker_header_decodes: u64,
    worker_score_calls: u64,
    worker_allocator: AllocationSample,
    shared_wait_ns: u64,
    shared_hold_ns: u64,
    shared_acquisitions: u64,
    policy_snapshot_ns: u64,
    card_preparation_ns: u64,
    model_diff_ns: u64,
    poster_dispatch_ns: u64,
    poster_slot_validations: u64,
    poster_fallback_scans: u64,
    poster_source_checks: u64,
    header_reads: u64,
    header_decodes: u64,
    score_calls: u64,
    model_replacements: u64,
    model_moves: u64,
    model_inserts: u64,
    model_removes: u64,
    model_sets: u64,
    allocator: AllocationSample,
}
struct Active {
    began: Instant,
    sample: Sample,
    recovery_counts: [u64; 3],
}
fn ns(value: std::time::Duration) -> u64 {
    u64::try_from(value.as_nanos()).unwrap_or(u64::MAX)
}
fn update(body: impl FnOnce(&mut Sample)) {
    if ENABLED.load(Ordering::Relaxed) {
        CURRENT.with(|active| {
            if let Some(active) = active.borrow_mut().as_mut() {
                body(&mut active.sample);
            }
        });
    }
}
pub(super) struct AllocationScope(bool);
impl AllocationScope {
    pub(super) fn begin() -> Self {
        let active =
            ENABLED.load(Ordering::Relaxed) && ALLOCATION_SCOPE.with(|scope| !scope.replace(true));
        if active {
            ALLOCATIONS.with(|sample| sample.set(AllocationSample::empty()));
            COUNTING.fetch_add(1, Ordering::Relaxed);
        }
        Self(active)
    }
    pub(super) fn finish(mut self) -> AllocationSample {
        let sample = if self.0 {
            ALLOCATIONS.with(Cell::get)
        } else {
            AllocationSample::empty()
        };
        self.stop();
        sample
    }
    fn stop(&mut self) {
        if self.0 {
            ALLOCATION_SCOPE.with(|scope| scope.set(false));
            COUNTING.fetch_sub(1, Ordering::Relaxed);
            self.0 = false;
        }
    }
}
impl Drop for AllocationScope {
    fn drop(&mut self) {
        self.stop();
    }
}
pub(super) struct Callback(bool);
impl Callback {
    pub(super) fn begin() -> Self {
        if !ENABLED.load(Ordering::Relaxed) {
            return Self(false);
        }
        let begin = CURRENT.with(|active| {
            if active.borrow().is_some() {
                return false;
            }
            *active.borrow_mut() = Some(Active {
                began: Instant::now(),
                sample: Sample::default(),
                recovery_counts: posters::search_recovery_counts(),
            });
            true
        });
        if begin {
            ALLOCATIONS.with(|sample| sample.set(AllocationSample::empty()));
            ALLOCATION_SCOPE.with(|scope| scope.set(true));
            COUNTING.fetch_add(1, Ordering::Relaxed);
        }
        Self(begin)
    }
}
impl Drop for Callback {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        COUNTING.fetch_sub(1, Ordering::Relaxed);
        ALLOCATION_SCOPE.with(|scope| scope.set(false));
        let mut active = CURRENT.with(|active| active.borrow_mut().take().unwrap());
        let recovery = posters::search_recovery_counts();
        active.sample.poster_slot_validations = recovery[0] - active.recovery_counts[0];
        active.sample.poster_fallback_scans = recovery[1] - active.recovery_counts[1];
        active.sample.poster_source_checks = recovery[2] - active.recovery_counts[2];
        active.sample.callback_ns = ns(active.began.elapsed());
        active.sample.allocator = ALLOCATIONS.with(Cell::get);
        SAMPLES.with(|samples| samples.borrow_mut().push(active.sample));
    }
}
pub(super) struct SharedLock {
    waiting: Option<Instant>,
    held: Option<Instant>,
}
impl SharedLock {
    pub(super) fn waiting() -> Self {
        Self {
            waiting: ENABLED.load(Ordering::Relaxed).then(Instant::now),
            held: None,
        }
    }
    pub(super) fn acquired(mut self) -> Self {
        if let Some(waiting) = self.waiting.take() {
            let now = Instant::now();
            update(|sample| {
                sample.shared_wait_ns += ns(now.duration_since(waiting));
                sample.shared_acquisitions += 1;
            });
            self.held = Some(now);
        }
        self
    }
}
impl Drop for SharedLock {
    fn drop(&mut self) {
        if let Some(held) = self.held {
            update(|sample| sample.shared_hold_ns += ns(held.elapsed()));
        }
    }
}
static WAIT_GENERATION: AtomicU64 = AtomicU64::new(0);
static WAIT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
pub(super) fn prepared_stats(
    ingress: u64,
    details: &SearchIngressDetails,
    stats: &SearchPreparationStats,
) {
    update(|sample| {
        sample.ingress_ns = ingress;
        sample.ingress_shared_wait_ns = details.wait_ns;
        sample.ingress_shared_hold_ns = details.hold_ns;
        sample.ingress_allocator = details.allocator;
        sample.worker_preparation_ns = stats.elapsed_ns;
        sample.worker_header_reads = stats.header_reads;
        sample.worker_header_decodes = stats.header_decodes;
        sample.worker_score_calls = stats.score_calls;
        sample.worker_allocator = stats.allocator;
    });
}
pub(super) fn publication_complete(generation: u64, sequence: u64) {
    if ENABLED.load(Ordering::Relaxed)
        && WAIT_GENERATION.load(Ordering::Acquire) == generation
        && sequence >= WAIT_SEQUENCE.load(Ordering::Acquire)
    {
        slint::quit_event_loop().unwrap();
    }
}
pub(super) fn header_read(decoded: bool) {
    update(|sample| {
        sample.header_reads += 1;
        sample.header_decodes += u64::from(decoded);
    });
}
pub(super) fn score_call() {
    update(|sample| sample.score_calls += 1);
}
pub(super) struct Phase {
    name: &'static str,
    began: Option<Instant>,
}
impl Phase {
    pub(super) fn begin(name: &'static str) -> Self {
        Self {
            name,
            began: ENABLED.load(Ordering::Relaxed).then(Instant::now),
        }
    }
}
impl Drop for Phase {
    fn drop(&mut self) {
        if let Some(began) = self.began {
            let elapsed = ns(began.elapsed());
            update(|sample| match self.name {
                "policy" => sample.policy_snapshot_ns += elapsed,
                "cards" => sample.card_preparation_ns += elapsed,
                "model" => sample.model_diff_ns += elapsed,
                _ => sample.poster_dispatch_ns += elapsed,
            });
        }
    }
}
pub(super) fn model_edit(kind: &str) {
    update(|sample| match kind {
        "replace" => sample.model_replacements += 1,
        "move" => sample.model_moves += 1,
        "insert" => sample.model_inserts += 1,
        "remove" => sample.model_removes += 1,
        _ => sample.model_sets += 1,
    });
}
fn take_sample() -> Sample {
    SAMPLES.with(|samples| {
        let mut samples = samples.borrow_mut();
        assert_eq!(
            samples.len(),
            1,
            "one real publication callback per scheduled delivery"
        );
        samples.pop().unwrap()
    })
}
fn percentile(samples: &[u64], percent: usize) -> u64 {
    let mut values = samples.to_vec();
    values.sort_unstable();
    values[((values.len() * percent).div_ceil(100)).saturating_sub(1)]
}
fn target(index: usize) -> SearchTarget {
    SearchTarget {
        addon_url: format!("https://ui05-{index}.invalid/manifest.json"),
        type_: "movie".into(),
        catalog_id: format!("fixed-{index}"),
        genre_options: Vec::new(),
        genre: String::new(),
        supports_skip: true,
        next_skip: 0,
        exhausted: false,
        page_fingerprints: HashSet::new(),
        results: Arc::default(),
    }
}
fn metadata(rows: usize, providers: usize) -> Vec<Vec<MetaPreview>> {
    let mut pages = vec![Vec::new(); providers];
    for row in 0..rows {
        let source = row % providers;
        let mut meta = MetaPreview {
            id: if row % 2 == 0 {
                format!("tt{:07}", 1_000_000 + row)
            } else {
                format!("opaque-{}", row / providers)
            },
            type_: if row % 11 == 0 { "series" } else { "movie" }.into(),
            name: match row % 5 {
                0 => "Signal".into(),
                1 => format!("Signal Journey {row}"),
                2 => format!("The Silent Signal {row}"),
                3 => format!("Sginal Adventure {row}"),
                _ => format!("Unrelated Story {row}"),
            },
            ..Default::default()
        };
        meta.extra
            .insert("year".into(), serde_json::json!(2020 + row % 7));
        unified_search::tag_catalog(&mut meta, &target(source).addon_url);
        pages[source].push(meta);
    }
    pages
}
type ResultKey = (String, String, String);
type Signature = Vec<(ResultKey, u32, String, String, String, serde_json::Value)>;
fn signature(metas: &[MetaPreview]) -> Signature {
    metas
        .iter()
        .map(|meta| {
            let (badge, context) = unified_search::card_text(meta);
            (
                unified_search::result_key(meta),
                search_relevance_score("Signal", meta),
                meta.name.clone(),
                badge,
                context,
                meta.extra
                    .get("novaLocalSearchAction")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
            )
        })
        .collect()
}
// Match Discover's actual button label, including its trusted caption.
// Title alone can select a different unbadged row with the same name, or
// find nothing when only badged rows are mounted by the viewport.
fn card_accessible_label(card: &MediaCard) -> String {
    let mut label = card.title.to_string();
    if !card.badge.is_empty() {
        label.push_str(", ");
        label.push_str(card.badge.as_str());
        if !card.year.is_empty() {
            label.push_str(", ");
            label.push_str(card.year.as_str());
        }
    }
    label
}

#[test]
fn publication_fixture_uses_discover_card_accessible_labels() {
    for (badge, year, expected) in [
        ("", "2026", "Signal"),
        ("Saved", "", "Signal, Saved"),
        ("Saved", "2026", "Signal, Saved, 2026"),
    ] {
        let card = MediaCard {
            title: "Signal".into(),
            badge: badge.into(),
            year: year.into(),
            ..Default::default()
        };
        assert_eq!(card_accessible_label(&card), expected);
    }
}
fn deliver(
    bridge: &Bridge,
    generation: u64,
    pages: Vec<(usize, Option<Vec<MetaPreview>>)>,
) -> Sample {
    let bridge = bridge.clone();
    WAIT_GENERATION.store(generation, Ordering::Release);
    WAIT_SEQUENCE.store(u64::MAX, Ordering::Release);
    profiles::invoke_account(move || {
        bridge.apply_search_results(generation, pages, false);
        if std::env::var_os("NOVA_UI05_LEGACY").is_some() {
            slint::quit_event_loop().unwrap();
        } else {
            WAIT_SEQUENCE.store(
                bridge.shared.lock().unwrap().search_projection.requested,
                Ordering::Release,
            );
        }
    })
    .unwrap();
    ENABLED.store(true, Ordering::Relaxed);
    slint::run_event_loop().unwrap();
    ENABLED.store(false, Ordering::Relaxed);
    WAIT_GENERATION.store(0, Ordering::Release);
    take_sample()
}

#[test]
#[ignore = "explicit native UI05 publication baseline; no timing assertions"]
fn search_publication_native_baseline() {
    const CHILD: &str = "NOVA_UI05_PUBLICATION_ROOT";
    let Some(root) = std::env::var_os(CHILD) else {
        let root = std::env::temp_dir().join(format!("nova-ui05-baseline-{}", std::process::id()));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, &root)
            .args([
                "--exact",
                "app::catalog::search_publication_bench::search_publication_native_baseline",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let completed = root.join("completed").is_file();
        let _ = std::fs::remove_dir_all(root);
        assert!(
            output.status.success() && completed,
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        print!("{}", String::from_utf8_lossy(&output.stdout));
        return;
    };
    let root = PathBuf::from(root);
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = AppWindow::new().unwrap();
    app.set_show_home(false);
    app.set_discover_search_open(true);
    app.set_search_text("Signal".into());
    app.set_discover_search_animate_results(false);
    app.set_discover_scroll_y(137.0);
    app.window().set_size(slint::PhysicalSize::new(1280, 800));
    app.show().unwrap();
    let player = crate::player::Player::setup(&app);
    #[cfg(feature = "desktop")]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        DownloadCoordinator::new(root.join("downloads")),
    );
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        DownloadCoordinator::new(root.join("downloads")),
    );
    let repeats = std::env::var("NOVA_UI05_REPEATS")
        .ok()
        .map(|v| v.parse::<usize>().unwrap())
        .unwrap_or(3);
    assert!((1..=100).contains(&repeats));
    let sizes: Vec<usize> = std::env::var("NOVA_UI05_ROWS")
        .unwrap_or_else(|_| "100,1000,10000".into())
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert!(!sizes.is_empty() && sizes.iter().all(|n| [100, 1000, 10000].contains(n)));
    let mut exact_output =
        std::env::var_os("NOVA_UI05_SIGNATURES").map(|path| std::fs::File::create(path).unwrap());
    let mut expected_output = std::env::var_os("NOVA_UI05_EXPECT_SIGNATURES").map(|path| {
        use std::io::BufRead;
        std::io::BufReader::new(std::fs::File::open(path).unwrap())
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(&line.unwrap()).unwrap())
            .collect::<std::collections::VecDeque<_>>()
    });
    let mut generation = 100;
    for providers in [1, 10, 30] {
        for &rows in &sizes {
            let pages = metadata(rows, providers);
            let entries: Vec<LibraryEntry> = pages
                .iter()
                .flatten()
                .filter(|meta| meta.id.starts_with("tt") && meta.id.ends_with('0'))
                .map(|meta| {
                    serde_json::from_value(
                        serde_json::json!({"id":meta.id,"type_":meta.type_,"name":meta.name}),
                    )
                    .unwrap()
                })
                .collect();
            let header = serde_json::to_string(&MetaHeader {
                description: "fixed benchmark metadata ".repeat(8),
                year: "2026".into(),
                ..Default::default()
            })
            .unwrap();
            let headers: Vec<_> = pages
                .iter()
                .flatten()
                .map(|meta| (meta_header_key(&meta.type_, &meta.id), Some(header.clone())))
                .collect();
            storage::try_write_batch(&headers).unwrap();
            for order_name in ["forward", "reverse", "interleaved"] {
                let mut order: Vec<_> = (0..providers).collect();
                if order_name == "reverse" {
                    order.reverse();
                }
                if order_name == "interleaved" {
                    order.sort_by_key(|i| (i % 2, std::cmp::Reverse(*i)));
                }
                let mut callbacks = Vec::new();
                let mut waits = Vec::new();
                let mut holds = Vec::new();
                let mut first_latencies = Vec::new();
                let mut last_latencies = Vec::new();
                for repeat in 0..repeats {
                    generation += 1;
                    let mut oracle_targets: Vec<_> = (0..providers).map(target).collect();
                    {
                        let mut state = bridge.shared.lock().unwrap();
                        state.search = "Signal".into();
                        state.search_generation = generation;
                        state.search_targets = (0..providers).map(target).collect();
                        state.search_previews.clear();
                        state.search_pending_requests = providers;
                        state.entries = entries.clone();
                        // Fixed cached metadata only. No fixture addon may
                        // issue HTTP or retain a pending artwork recovery.
                        state.installed = vec![Installed {
                            available: true,
                            generation: 0,
                            url: "https://ui05-disabled.invalid/manifest.json".into(),
                            label: "UI05 fixed metadata".into(),
                            enabled: false,
                            configure_ok: None,
                            manifest: Manifest {
                                id: "ui05-disabled".into(),
                                version: "1".into(),
                                name: "UI05 fixed metadata".into(),
                                description: None,
                                resources: Vec::new(),
                                types: Vec::new(),
                                catalogs: Vec::new(),
                                id_prefixes: Vec::new(),
                                logo: None,
                                background: None,
                                extra: Default::default(),
                            },
                        }];
                        state.pending_artwork_recovery.clear();
                    }
                    app.set_search_results(Rc::new(VecModel::from(Vec::<MediaCard>::new())).into());
                    app.set_kb_active(true);
                    app.set_discover_kb_zone(3);
                    app.set_discover_kb_idx(0);
                    app.set_discover_search_animate_results(false);
                    let model_identity = app.get_search_results();
                    let mut anchor: Option<ResultKey> = None;
                    let mut reference_pixel = SharedPixelBuffer::<Rgba8Pixel>::new(1, 1);
                    reference_pixel
                        .make_mut_bytes()
                        .copy_from_slice(&[17, 31, 47, 255]);
                    let mut first = None;
                    let stream_started = Instant::now();
                    let mut validation_time = std::time::Duration::ZERO;
                    for (stage, &source) in order.iter().enumerate() {
                        let validation_started = Instant::now();
                        record_search_page_outcome(
                            &mut oracle_targets,
                            source,
                            Some(pages[source].clone()),
                        );
                        let oracle = {
                            let mut state = bridge.shared.lock().unwrap();
                            let actual_targets = std::mem::replace(
                                &mut state.search_targets,
                                oracle_targets.clone(),
                            );
                            let expected = unified_search::merge(
                                &state,
                                ranked_search_results("Signal", &state.search_targets),
                            );
                            oracle_targets =
                                std::mem::replace(&mut state.search_targets, actual_targets);
                            expected
                        };
                        let expected_signature = signature(&oracle);
                        validation_time += validation_started.elapsed();
                        let sample = deliver(
                            &bridge,
                            generation,
                            vec![(source, Some(pages[source].clone()))],
                        );
                        let delivered_at =
                            ns(stream_started.elapsed().saturating_sub(validation_time));
                        first.get_or_insert(delivered_at);
                        let validation_started = Instant::now();
                        let actual = bridge.shared.lock().unwrap().search_previews.clone();
                        assert_eq!(
                            signature(&actual),
                            expected_signature,
                            "stage ordering/score/action mismatch"
                        );
                        assert!(
                            !actual.is_empty(),
                            "each completed provider can publish without a fan-out barrier"
                        );
                        if stage + 1 == order.len() {
                            assert_eq!(actual.len(), rows);
                        }
                        assert!(
                            bridge
                                .shared
                                .lock()
                                .unwrap()
                                .pending_artwork_recovery
                                .is_empty()
                        );
                        if std::env::var_os("NOVA_UI05_LEGACY").is_some() {
                            assert_eq!(sample.header_reads, actual.len() as u64);
                            assert_eq!(sample.header_decodes, actual.len() as u64);
                            assert_eq!(sample.score_calls, actual.len() as u64);
                        } else {
                            assert_eq!(
                                sample.header_reads, 0,
                                "publication cannot read metadata cache"
                            );
                            assert_eq!(sample.header_decodes, 0);
                            assert_eq!(sample.score_calls, 0);
                            assert!(sample.worker_preparation_ns > 0);
                            assert!(sample.ingress_ns > 0);
                        }
                        assert!(sample.allocator.allocations > 0);
                        assert_eq!(sample.model_replacements, 0, "retain the existing VecModel");
                        assert!(std::ptr::eq(
                            model_identity.as_any(),
                            app.get_search_results().as_any()
                        ));
                        assert!(
                            !app.get_discover_search_animate_results(),
                            "retained result publication cannot rearm entrance"
                        );
                        if let Some(key) = anchor.as_ref() {
                            let at = actual
                                .iter()
                                .position(|meta| &unified_search::result_key(meta) == key)
                                .unwrap();
                            assert_eq!(
                                app.get_discover_kb_idx() as usize,
                                at,
                                "focused owner identity survives staged reorder"
                            );
                            let card = app.get_search_results().row_data(at).unwrap();
                            assert!(card.is_loaded);
                            assert_eq!(
                                card.poster.to_rgba8().unwrap().as_bytes(),
                                reference_pixel.as_bytes()
                            );
                        } else {
                            let key = unified_search::result_key(&actual[0]);
                            let model = app.get_search_results();
                            let model = model
                                .as_any()
                                .downcast_ref::<VecModel<MediaCard>>()
                                .unwrap();
                            let mut card = model.row_data(0).unwrap();
                            card.poster = Image::from_rgba8(reference_pixel.clone());
                            card.is_loaded = true;
                            model.set_row_data(0, card);
                            anchor = Some(key);
                        }
                        for (index, meta) in actual.iter().enumerate() {
                            let card = app.get_search_results().row_data(index).unwrap();
                            assert_eq!(card.id.as_str(), meta.id);
                            assert_eq!(card.title.as_str(), meta.title());
                            assert_eq!(card.badge.as_str(), unified_search::card_text(meta).0);
                            assert_eq!(card.year.as_str(), unified_search::card_text(meta).1);
                        }
                        let manifest = serde_json::json!({"providers":providers,"rows":rows,"order":order_name,"stage":stage,"source":source,"signature":expected_signature});
                        if repeat == 0 {
                            use std::io::Write;
                            if let Some(file) = exact_output.as_mut() {
                                writeln!(file, "{manifest}").unwrap();
                            }
                            if let Some(expected) = expected_output.as_mut() {
                                assert_eq!(
                                    expected.pop_front().unwrap(),
                                    manifest,
                                    "saved native baseline signature mismatch"
                                );
                            }
                        }
                        println!(
                            "UI05_CALLBACK {}",
                            serde_json::json!({"providers":providers,"rows":rows,"order":order_name,"repeat":repeat,"stage":stage,"visible":actual.len(),"source":source,"delivery_ns":delivered_at,"signature":nova_providers::catalog_grouping::projection_fingerprint(&expected_signature),"sample":sample})
                        );
                        callbacks.push(sample.callback_ns);
                        waits.push(sample.shared_wait_ns);
                        holds.push(sample.shared_hold_ns);
                        if stage + 1 == order.len() {
                            last_latencies.push(delivered_at);
                        }
                        validation_time += validation_started.elapsed();
                    }
                    first_latencies.push(first.unwrap());
                    // A steady-state repaint must retain model/image/focus and
                    // not restart the entrance before a new 40ms reveal timer.
                    // Let Discover's deferred focus-follow settle naturally.
                    // Under viewport mounting, row zero need not be present:
                    // the retained logical focus is the visible card to test.
                    assert!(app.get_kb_active());
                    assert_eq!(app.get_discover_kb_zone(), 3);
                    assert!(app.get_discover_search_open());
                    assert!(!app.get_show_home());
                    let focused_before = app.get_discover_kb_idx();
                    let focused_key = anchor.as_ref().unwrap();
                    assert_eq!(
                        &unified_search::result_key(
                            &bridge.shared.lock().unwrap().search_previews[focused_before as usize]
                        ),
                        focused_key,
                    );
                    let focused_label = card_accessible_label(
                        &app.get_search_results()
                            .row_data(focused_before as usize)
                            .unwrap(),
                    );
                    for _ in 0..10 {
                        i_slint_backend_testing::mock_elapsed_time(
                            std::time::Duration::from_millis(100),
                        );
                        if let Some(row) =
                            i_slint_backend_testing::ElementHandle::find_by_accessible_label(
                                &app,
                                &focused_label,
                            )
                            .next()
                        {
                            let _ = row.computed_opacity();
                        }
                    }
                    let opacity = || {
                        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
                                &app, &focused_label,
                            )
                            .next()
                            .unwrap_or_else(|| panic!(
                                "headless Discover instantiates the retained focused delegate: label={focused_label:?}, focused_index={}, search_open={}, scope={}, search_scroll={}, rows={}",
                                app.get_discover_kb_idx(), app.get_discover_search_open(), app.get_search_scope(),
                                app.get_discover_search_scroll_y(), app.get_search_results().row_count(),
                            ))
                            .computed_opacity()
                    };
                    assert_eq!(app.get_discover_kb_idx(), focused_before);
                    assert!(
                        opacity() > 0.99,
                        "settled focused search delegate is visible"
                    );
                    let prior = signature(&bridge.shared.lock().unwrap().search_previews);
                    let browse_scroll = app.get_discover_scroll_y();
                    let search_scroll = app.get_discover_search_scroll_y();
                    let repaint = deliver(&bridge, generation, Vec::new());
                    assert_eq!(
                        signature(&bridge.shared.lock().unwrap().search_previews),
                        prior
                    );
                    assert_eq!(
                        repaint.model_moves
                            + repaint.model_inserts
                            + repaint.model_removes
                            + repaint.model_replacements,
                        0
                    );
                    assert!(!app.get_discover_search_animate_results());
                    assert_eq!(app.get_discover_kb_idx(), focused_before);
                    assert_eq!(
                        app.get_discover_scroll_y(),
                        browse_scroll,
                        "search repaint preserves independent browse scroll"
                    );
                    assert_eq!(
                        app.get_discover_search_scroll_y(),
                        search_scroll,
                        "search repaint preserves its settled focus-follow viewport"
                    );
                    assert!(std::ptr::eq(
                        model_identity.as_any(),
                        app.get_search_results().as_any()
                    ));
                    let key = anchor.as_ref().unwrap();
                    let at = bridge
                        .shared
                        .lock()
                        .unwrap()
                        .search_previews
                        .iter()
                        .position(|meta| &unified_search::result_key(meta) == key)
                        .unwrap();
                    let card = app.get_search_results().row_data(at).unwrap();
                    assert!(card.is_loaded);
                    assert_eq!(
                        card.poster.to_rgba8().unwrap().as_bytes(),
                        reference_pixel.as_bytes()
                    );
                    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(
                        20,
                    ));
                    assert!(
                        opacity() > 0.99,
                        "retained delegate cannot start another entrance"
                    );
                    assert!(app.get_kb_active());
                    assert_eq!(app.get_discover_kb_zone(), 3);
                    assert_eq!(app.get_discover_kb_idx(), focused_before);
                    assert_eq!(app.get_discover_search_scroll_y(), search_scroll);
                    assert_eq!(app.get_discover_scroll_y(), browse_scroll);
                }
                println!(
                    "UI05_SUMMARY {}",
                    serde_json::json!({"providers":providers,"rows":rows,"order":order_name,"repeats":repeats,"callbacks":callbacks.len(),"callback_ns":{"p50":percentile(&callbacks,50),"p95":percentile(&callbacks,95),"p99":percentile(&callbacks,99)},"shared_wait_ns":{"p50":percentile(&waits,50),"p95":percentile(&waits,95),"p99":percentile(&waits,99)},"shared_hold_ns":{"p50":percentile(&holds,50),"p95":percentile(&holds,95),"p99":percentile(&holds,99)},"first_delivery_ns":{"p50":percentile(&first_latencies,50),"p95":percentile(&first_latencies,95),"p99":percentile(&first_latencies,99)},"last_delivery_ns":{"p50":percentile(&last_latencies,50),"p95":percentile(&last_latencies,95),"p99":percentile(&last_latencies,99)}})
                );
            }
        }
    }
    if let Some(expected) = expected_output {
        assert!(expected.is_empty(), "all saved stages replayed");
    }
    std::fs::write(root.join("completed"), "ok").unwrap();
}
