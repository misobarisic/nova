//! The Detail hero's age rating ("TV-14", "PG-13"). An addon's own meta field
//! wins (`DetailExtras::age_rating`); otherwise, with a TMDB key, the rating
//! TMDB lists for the viewer's region. Cached per title like other rebuildable
//! metadata, so reopening a title costs no request.
use super::*;

const KEY_PREFIX: &str = "age_rating:v1:";
const TTL_SECS: u64 = 30 * 24 * 60 * 60;

#[derive(Serialize, Deserialize)]
struct Saved {
    rating: String,
    fetched_at: u64,
}

fn key(type_: &str, id: &str) -> String {
    format!("{KEY_PREFIX}{type_}\u{1}{id}")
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
        let Some((type_, id, token)) = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .filter(|m| m.details.age_rating.is_empty())
            .map(|m| (m.type_.clone(), m.id.clone(), m.open_token.clone()))
        else {
            return;
        };
        if let Some(saved) = read_json::<Saved>(&key(&type_, &id))
            && now_secs().saturating_sub(saved.fetched_at) < TTL_SECS
        {
            if !saved.rating.is_empty() {
                apply(self, &token, saved.rating);
            }
            return;
        }
        let tmdb = tmdb::Settings::from_settings(&self.shared.lock().unwrap().cache_settings);
        if !tmdb.configured() || profile_policy::restricted() {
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
                let mut fetch = |url: &str| {
                    if requests == 0 {
                        return None;
                    }
                    requests -= 1;
                    net::fetch_metadata_bytes(url, Duration::from_secs(4), RESPONSE_LIMIT).ok()
                };
                let rating = tmdb::content_rating(&seed, &tmdb, &mut fetch).unwrap_or_default();
                // Remember "none" too, so titles without a rating stay quiet.
                write_json(
                    &key(&type_, &id),
                    &Saved {
                        rating: rating.clone(),
                        fetched_at: now_secs(),
                    },
                );
                if rating.is_empty() {
                    return;
                }
                let _ = profiles::invoke_from_event_loop(move || apply(&bridge, &token, rating));
            });
        });
    }
}
