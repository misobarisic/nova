//! The Detail hero's age rating ("TV-14", "PG-13"). An addon's own meta field
//! wins (`DetailExtras::age_rating`); otherwise, with a TMDB key, the rating
//! TMDB lists for the viewer's region. Cached per title like other rebuildable
//! metadata, so reopening a title costs no request.
use super::*;

const KEY_PREFIX: &str = "age_rating:v2:";
const TTL_SECS: u64 = 30 * 24 * 60 * 60;

/// Keys with a TMDB request running: reopening a title or switching tabs
/// before the answer lands must not start the same lookup again.
static IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

#[derive(Serialize, Deserialize)]
struct Saved {
    rating: String,
    fetched_at: u64,
}

/// Per UI language: a Croatian UI asks TMDB for the HR rating first.
fn key(language: &str, type_: &str, id: &str) -> String {
    format!("{KEY_PREFIX}{language}\u{1}{type_}\u{1}{id}")
}

/// Whether `rating` is the one TMDB gave this title, so the meta header cache
/// keeps only addon ratings and a TMDB one still expires with its TTL.
pub(in crate::app) fn is_tmdb_rating(language: &str, type_: &str, id: &str, rating: &str) -> bool {
    read_json::<Saved>(&key(language, type_, id)).is_some_and(|saved| saved.rating == rating)
}

/// Drop expired ratings, and the v1 keys this format replaced. Runs off the
/// UI thread with the local cache cleanup.
pub(in crate::app) fn prune(now: u64) {
    let mut stale = Vec::new();
    for prefix in ["age_rating:v1:", KEY_PREFIX] {
        let Ok(rows) = storage::try_scan_prefix(prefix) else {
            continue;
        };
        stale.extend(
            rows.into_iter()
                .filter(|(_, value)| {
                    prefix != KEY_PREFIX
                        || serde_json::from_str::<Saved>(value).map_or(true, |saved| {
                            now.saturating_sub(saved.fetched_at) >= TTL_SECS
                        })
                })
                .map(|(key, _)| (key, None)),
        );
    }
    if !stale.is_empty()
        && let Err(error) = storage::try_write_batch(&stale)
    {
        storage::report(error);
    }
}

/// Set the rating if the same opening is still shown and has none yet.
fn apply(bridge: &Bridge, token: &Arc<()>, rating: String) {
    let applied = {
        let mut state = bridge.shared.lock().unwrap();
        match state.modal_item.as_mut() {
            Some(modal)
                if Arc::ptr_eq(&modal.open_token, token) && modal.details.age_rating.is_empty() =>
            {
                modal.details.age_rating = rating;
                true
            }
            _ => false,
        }
    };
    if applied {
        bridge.publish_detail_extras();
    }
}

impl Bridge {
    pub(in crate::app) fn load_detail_age_rating(&self) {
        let (tmdb, language, open) = {
            let state = self.shared.lock().unwrap();
            (
                tmdb::Settings::from_settings(&state.cache_settings),
                state.cache_settings.language.code().to_owned(),
                state
                    .modal_item
                    .as_ref()
                    .filter(|m| m.details.age_rating.is_empty())
                    .map(|m| (m.type_.clone(), m.id.clone(), m.open_token.clone())),
            )
        };
        let Some((type_, id, token)) = open else {
            return;
        };
        let cache_key = key(&language, &type_, &id);
        if let Some(saved) = read_json::<Saved>(&cache_key)
            && now_secs().saturating_sub(saved.fetched_at) < TTL_SECS
        {
            if !saved.rating.is_empty() {
                apply(self, &token, saved.rating);
            }
            return;
        }
        if !tmdb.configured() || profile_policy::restricted() {
            return;
        }
        if !IN_FLIGHT.lock().unwrap().insert(cache_key.clone()) {
            return;
        }
        let context = profiles::capture();
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            profiles::with_context(context, || {
                let seed = MetaPreview {
                    id: id.clone(),
                    type_: type_.clone(),
                    ..Default::default()
                };
                let mut requests = 3;
                let mut failed = false;
                let mut fetch = |url: &str| {
                    if requests == 0 {
                        return None;
                    }
                    requests -= 1;
                    let bytes =
                        net::fetch_metadata_bytes(url, Duration::from_secs(4), RESPONSE_LIMIT).ok();
                    failed |= bytes.is_none();
                    bytes
                };
                let rating = tmdb::content_rating(&seed, &tmdb, &mut fetch).unwrap_or_default();
                // Remember "none" too, so titles without a rating stay quiet,
                // but only when TMDB answered: offline or a bad key must not
                // hide ratings for a month.
                if !rating.is_empty() || !failed {
                    write_json(
                        &cache_key,
                        &Saved {
                            rating: rating.clone(),
                            fetched_at: now_secs(),
                        },
                    );
                }
                IN_FLIGHT.lock().unwrap().remove(&cache_key);
                if rating.is_empty() {
                    return;
                }
                let _ = profiles::invoke_from_event_loop(move || apply(&bridge, &token, rating));
            });
        });
    }
}
