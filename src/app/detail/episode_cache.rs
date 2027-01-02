//! Cached episodes and title headers on disk.
use super::*;

/// Directory holding cached episode lists (keyed by meta type + item id).
#[allow(dead_code)]
#[cfg(feature = "desktop")]
pub(crate) fn episodes_cache_dir() -> PathBuf {
    app_cache_dir().join("episodes")
}

/// Cache file name for one item's episode list.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn episodes_cache_path_in(dir: &Path, type_: &str, id: &str) -> PathBuf {
    let key = format!("{type_}\u{1}{id}");
    dir.join(format!("{:016x}.json", fnv1a(key.as_bytes())))
}

/// Core: read a cached episode list (None when absent/unreadable/corrupt).
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn read_cached_episodes(dir: &Path, type_: &str, id: &str) -> Option<Vec<Video>> {
    let text = fs::read_to_string(episodes_cache_path_in(dir, type_, id)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Core: persist an episode list.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn write_cached_episodes(dir: &Path, type_: &str, id: &str, videos: &[Video]) {
    if fs::create_dir_all(dir).is_err() {
        eprintln!("nova: could not create episodes cache dir {:?}", dir);
        return;
    }
    let contents = match serde_json::to_string_pretty(videos) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("nova: could not serialise episode cache: {e}");
            return;
        }
    };
    if let Err(e) = atomic_write(&episodes_cache_path_in(dir, type_, id), &contents) {
        eprintln!("nova: could not write episode cache: {e}");
    }
}

/// App-level wrappers over the episode cache in the KV store.
pub(crate) fn episodes_key(type_: &str, id: &str) -> String {
    format!("episodes:{type_}\u{1}{id}")
}

pub(crate) fn read_episodes_cache_for(type_: &str, id: &str) -> Option<Vec<Video>> {
    #[cfg(test)]
    EPISODE_READ_TRACE.with(|trace| {
        if let Some(reads) = trace.borrow_mut().as_mut() {
            reads.push((type_.to_owned(), id.to_owned()));
        }
    });
    read_json::<Vec<Video>>(&episodes_key(type_, id))
}

#[cfg(test)]
thread_local! {
    static EPISODE_READ_TRACE: std::cell::RefCell<Option<Vec<(String, String)>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(in crate::app) fn trace_episode_reads(action: impl FnOnce()) -> Vec<(String, String)> {
    EPISODE_READ_TRACE.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
    action();
    EPISODE_READ_TRACE.with(|trace| trace.borrow_mut().take().unwrap())
}

pub(super) fn retain_episode_artwork(videos: &mut [Video], cached: &[Video]) {
    let cached = cached
        .iter()
        .filter(|video| !video.id.is_empty())
        .map(|video| (video.id.as_str(), video))
        .collect::<std::collections::HashMap<_, _>>();
    for video in videos {
        if video
            .thumbnail
            .as_ref()
            .is_none_or(|url| url.trim().is_empty())
            && let Some(previous) = cached.get(video.id.as_str())
        {
            // Native IDs are the stable identity; season numbers may have
            // changed through enrichment. Never transfer artwork by position.
            video.thumbnail = previous.thumbnail.clone();
        }
    }
}

/// Save and return the same reconciled list consumed by Detail, prefetch and
/// Home. The stable cache key supplies the baseline across provider refreshes;
/// the complete parent response is required to prove cross-ID episode matches.
pub(super) static EPISODE_RECONCILE: Mutex<()> = Mutex::new(());

pub(crate) fn write_episode_meta_cache_for(type_: &str, id: &str, item: &MetaItem) -> Vec<Video> {
    write_episode_meta_cache_guarded(type_, id, item, || true).unwrap_or_default()
}

pub(in crate::app) fn write_episode_meta_cache_guarded(
    type_: &str,
    id: &str,
    item: &MetaItem,
    current: impl FnOnce() -> bool,
) -> Option<Vec<Video>> {
    if !meta_matches_request(item, type_, id) {
        return None;
    }
    // Detail, Home and prefetch may finish on different workers. Their
    // read/reconcile/write must be one transaction so a sparse late reply
    // cannot overwrite coverage discovered by a concurrent full response.
    let _guard = EPISODE_RECONCILE.lock().unwrap();
    if !current() {
        return None;
    }
    let mut item = item.clone();
    item.videos.retain(|v| v.season.is_some());
    let known = read_episodes_cache_for(type_, id).unwrap_or_default();
    let mut videos = nova_providers::reconcile_episode_metadata(&item, &known);
    release_reminders::annotate_season_completion(&item, &mut videos);
    Some(write_episodes_cache_for(type_, id, &videos))
}

pub(crate) fn write_episodes_cache_for(type_: &str, id: &str, videos: &[Video]) -> Vec<Video> {
    let mut videos = videos.to_vec();
    if let Some(cached) = read_episodes_cache_for(type_, id) {
        retain_episode_artwork(&mut videos, &cached);
    }
    write_json(&episodes_key(type_, id), &videos);
    progress_projection::metadata_changed();
    smart_offline::trigger();
    videos
}

pub(crate) fn meta_header_key(type_: &str, id: &str) -> String {
    format!("meta_header:{type_}\u{1}{id}")
}

pub(crate) fn read_meta_header_for(type_: &str, id: &str) -> Option<MetaHeader> {
    read_json::<MetaHeader>(&meta_header_key(type_, id))
}

/// Header merges run on fetch workers, the Stremio worker and the UI thread.
/// Read-merge-write must be one step, or one writer drops another's fields.
pub(super) static META_HEADER_WRITE: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn write_meta_header_for(type_: &str, id: &str, header: &MetaHeader) {
    {
        let _guard = META_HEADER_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        write_json(&meta_header_key(type_, id), header);
    }
    meta_header_changed();
}

/// Save the header Detail shows without blocking the UI thread. One writer
/// takes every request in turn, so an older reply cannot land over a newer one.
pub(super) fn save_detail_header(
    type_: String,
    id: String,
    mut header: MetaHeader,
    language: String,
    overwrite: bool,
) {
    type Save = Box<dyn FnOnce() + Send>;
    static WRITER: LazyLock<Option<Mutex<std::sync::mpsc::Sender<Save>>>> = LazyLock::new(|| {
        let (sender, saves) = std::sync::mpsc::channel::<Save>();
        std::thread::Builder::new()
            .name("nova-detail-header".into())
            .spawn(move || saves.into_iter().for_each(|save| save()))
            .ok()
            .map(|_| Mutex::new(sender))
    });
    let context = profiles::capture();
    let save: Save = Box::new(move || {
        profiles::with_context(context, || {
            // A TMDB rating has its own expiring cache (`similar::age_rating`);
            // saved here it would pass for the addon's and never refresh.
            if !header.details.age_rating.is_empty()
                && similar::age_rating::is_tmdb_rating(
                    &language,
                    &type_,
                    &id,
                    &header.details.age_rating,
                )
            {
                header.details.age_rating.clear();
            }
            if !overwrite {
                merge_meta_header_for(&type_, &id, &header);
                return;
            }
            {
                let _guard = META_HEADER_WRITE.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(cached) = read_meta_header_for(&type_, &id) {
                    header.poster_url = cached.poster_url;
                }
                write_json(&meta_header_key(&type_, &id), &header);
            }
            meta_header_changed();
        })
    });
    let unsent = match WRITER.as_ref() {
        Some(writer) => writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(save)
            .err()
            .map(|error| error.0),
        None => Some(save),
    };
    if let Some(save) = unsent {
        save();
    }
}

fn meta_header_changed() {
    if let Some(bridge) = super::bridge::with_global_bridge(Clone::clone) {
        bridge.smart_collection_metadata_changed();
    }
}

/// Build a header snapshot from a fetched meta item (empty when the addon
/// sent nothing usable).
pub(crate) fn meta_header_from_item(item: &MetaItem) -> MetaHeader {
    let mut preview = item.preview.clone();
    preview.extra.extend(item.extra.clone());
    tracking::remember_source(&preview);
    MetaHeader {
        details: detail_extras::DetailExtras::from_item(item),
        // Persist only decoded poster URLs (published by the image pipeline).
        // A metadata URL alone may still return 404 or fail to decode.
        poster_url: String::new(),
        background_url: item.preview.background.clone().unwrap_or_default(),
        logo_url: item.preview.logo.clone().unwrap_or_default(),
        description: item.preview.description.clone().unwrap_or_default(),
        genres: item.preview.genres.clone(),
        year: item.preview.year_str().unwrap_or_default(),
        season_backdrops: item.season_backdrops(),
    }
}

/// An HTTP success is not enough: a buggy endpoint may return a different
/// title or media type. Never cache/apply that response under the requested ID.
pub(crate) fn meta_matches_request(item: &MetaItem, type_: &str, id: &str) -> bool {
    item.preview.id == id && item.preview.type_ == type_
}

/// Whether the header cache holds usable text (description or genres) for
/// `(type_, id)`. Used to decide prefetch skips: episodes alone aren't
/// enough, or pills + synopsis would still need a network round-trip.
pub(crate) fn header_text_cached(type_: &str, id: &str) -> bool {
    read_meta_header_for(type_, id)
        .map(|h| !h.description.is_empty() || !h.genres.is_empty())
        .unwrap_or(false)
}

/// Merge `fresh` into the cached header for `(type_, id)`, filling empty
/// text slots and updating supplied season-art URLs. Returns true when the
/// stored value changed (or was created with non-empty content).
pub(crate) fn merge_meta_header_for(type_: &str, id: &str, fresh: &MetaHeader) -> bool {
    if fresh.poster_url.is_empty()
        && fresh.background_url.is_empty()
        && fresh.logo_url.is_empty()
        && fresh.description.is_empty()
        && fresh.genres.is_empty()
        && fresh.year.is_empty()
        && fresh.season_backdrops.is_empty()
        && fresh.details == Default::default()
    {
        return false;
    }
    let guard = META_HEADER_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut cached = read_meta_header_for(type_, id).unwrap_or_default();
    let mut touched = false;
    touched |= cached.details.merge(&fresh.details);
    for (&season, url) in &fresh.season_backdrops {
        // A newer season image replaces an older cached URL even when text
        // stays gap-filled for a finished show.
        if cached.season_backdrops.get(&season) != Some(url) {
            cached.season_backdrops.insert(season, url.clone());
            touched = true;
        }
    }
    if !fresh.poster_url.trim().is_empty() && cached.poster_url != fresh.poster_url {
        cached.poster_url = fresh.poster_url.clone();
        touched = true;
    }
    if !fresh.background_url.trim().is_empty() && cached.background_url != fresh.background_url {
        cached.background_url = fresh.background_url.clone();
        touched = true;
    }
    if !fresh.logo_url.trim().is_empty() && cached.logo_url != fresh.logo_url {
        cached.logo_url = fresh.logo_url.clone();
        touched = true;
    }
    if cached.description.is_empty() && !fresh.description.is_empty() {
        cached.description = fresh.description.clone();
        touched = true;
    }
    if cached.genres.is_empty() && !fresh.genres.is_empty() {
        cached.genres.clone_from(&fresh.genres);
        touched = true;
    }
    if cached.year.is_empty() && !fresh.year.is_empty() {
        cached.year.clone_from(&fresh.year);
        touched = true;
    }
    if touched {
        write_json(&meta_header_key(type_, id), &cached);
    }
    drop(guard);
    if touched {
        meta_header_changed();
    }
    touched
}
