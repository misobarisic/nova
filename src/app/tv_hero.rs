//! TV Home hero that follows the focused card (`TvHero` global).
//!
//! The page reports the focused card after a short debounce; this resolves the
//! title's synopsis, meta line and backdrop from data Home already holds (the
//! catalog previews behind the rows, then My Library entries) and publishes
//! them. The backdrop comes from the decoded-image cache when it is there and
//! is fetched otherwise; a late image is dropped when focus has moved on.
use super::*;
use slint::{ComponentHandle, Model};
use std::cell::RefCell;
use std::collections::HashMap;

/// What the hero shows for one title.
#[derive(Clone, Default, Debug, PartialEq)]
pub(super) struct HeroInfo {
    pub key: String,
    pub title: String,
    pub kind: String,
    pub meta: String,
    pub description: String,
    pub backdrop_urls: Vec<String>,
}

/// "2021 · 52 min · ★ 8.4 · Drama · Mystery", skipping what is missing.
pub(super) fn hero_meta(year: &str, runtime: &str, rating: &str, genres: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in [year, runtime] {
        if !part.trim().is_empty() {
            parts.push(part.trim().to_owned());
        }
    }
    if !rating.trim().is_empty() {
        parts.push(format!("★ {}", rating.trim()));
    }
    let genres: Vec<&str> = genres
        .iter()
        .map(|genre| genre.trim())
        .filter(|genre| !genre.is_empty())
        .take(3)
        .collect();
    if !genres.is_empty() {
        parts.push(genres.join(" · "));
    }
    parts.join("  ·  ")
}

fn kind_label(media_type: &str) -> String {
    match media_type {
        "series" | "anime" => text::tr("Series").to_owned(),
        "movie" => text::tr("Movie").to_owned(),
        _ => String::new(),
    }
}

fn push_url(urls: &mut Vec<String>, url: Option<&str>) {
    if let Some(url) = url.map(str::trim).filter(|url| !url.is_empty())
        && !urls.iter().any(|existing| existing == url)
    {
        urls.push(url.to_owned());
    }
}

fn from_preview(preview: &MetaPreview) -> HeroInfo {
    let mut backdrop_urls = Vec::new();
    push_url(&mut backdrop_urls, preview.background.as_deref());
    push_url(&mut backdrop_urls, preview.poster.as_deref());
    HeroInfo {
        key: format!("{}/{}", preview.type_, preview.id),
        title: preview.title(),
        kind: kind_label(&preview.type_),
        meta: hero_meta(
            &preview.year_str().unwrap_or_default(),
            preview.runtime.as_deref().unwrap_or_default(),
            &preview.rating_str().unwrap_or_default(),
            &preview.genres,
        ),
        description: preview.description.clone().unwrap_or_default(),
        backdrop_urls,
    }
}

fn from_library(entry: &LibraryEntry, key: String, art_url: &str) -> HeroInfo {
    let mut backdrop_urls = Vec::new();
    push_url(&mut backdrop_urls, Some(&entry.background_url));
    push_url(&mut backdrop_urls, Some(art_url));
    push_url(&mut backdrop_urls, Some(&entry.poster_url));
    HeroInfo {
        key,
        title: entry.name.clone(),
        kind: kind_label(&entry.type_),
        meta: hero_meta(&entry.year, "", "", &entry.genres),
        description: entry.description.clone(),
        backdrop_urls,
    }
}

thread_local! {
    // Remembered card per Home catalog row; lives as long as the UI thread,
    // so it survives the page being rebuilt behind Detail.
    static ROW_MEMORY: RefCell<HashMap<i32, i32>> = RefCell::new(HashMap::new());
}

impl Bridge {
    /// Resolve the focused card (see `TvHero.focused`) without touching the UI.
    fn tv_hero_info(&self, app: &AppWindow, kind: i32, index: i32) -> Option<HeroInfo> {
        let index = usize::try_from(index).ok()?;
        // Identity and fallbacks come from the row the page is showing.
        let (media_type, id, title, art_url) = match kind {
            1 | 4 => {
                let rows = if kind == 1 {
                    app.get_home_continue()
                } else {
                    app.get_home_new_episodes()
                };
                let row = rows.row_data(index)?;
                (
                    row.media_type.to_string(),
                    row.id.to_string(),
                    row.title.to_string(),
                    row.art_url.to_string(),
                )
            }
            2 => {
                let row = app.get_home_upcoming().row_data(index)?;
                (
                    "series".to_owned(),
                    row.id.to_string(),
                    row.title.to_string(),
                    row.art_url.to_string(),
                )
            }
            3 => {
                let cards = app.get_home_catalog_cards();
                let card = cards
                    .iter()
                    .find(|card| card.flat_index as usize == index)?;
                let preview = self
                    .shared
                    .lock()
                    .unwrap()
                    .home_catalog_row_items
                    .get(index)
                    .cloned();
                if let Some(preview) = preview.filter(|p| p.id == card.id.as_str()) {
                    return Some(from_preview(&preview));
                }
                (
                    card.media_type.to_string(),
                    card.id.to_string(),
                    card.title.to_string(),
                    card.poster_url.to_string(),
                )
            }
            _ => return None,
        };
        let key = format!("{media_type}/{id}");
        let entry = {
            let state = self.shared.lock().unwrap();
            state.entries.iter().find(|entry| entry.id == id).cloned()
        };
        Some(match entry {
            Some(entry) => from_library(&entry, key, &art_url),
            None => {
                let mut backdrop_urls = Vec::new();
                push_url(&mut backdrop_urls, Some(&art_url));
                HeroInfo {
                    key,
                    title,
                    kind: kind_label(&media_type),
                    backdrop_urls,
                    ..Default::default()
                }
            }
        })
    }

    pub(super) fn tv_hero_focused(&self, kind: i32, index: i32) {
        let Some(app) = self.app() else { return };
        let Some(info) = self.tv_hero_info(&app, kind, index) else {
            return;
        };
        let hero = app.global::<nova_ui::TvHero>();
        if hero.get_key() == info.key.as_str() {
            return;
        }
        hero.set_title(info.title.as_str().into());
        hero.set_kind(info.kind.as_str().into());
        hero.set_meta(info.meta.as_str().into());
        hero.set_description(info.description.as_str().into());
        let cached = info
            .backdrop_urls
            .iter()
            .find_map(|url| decoded_cache_get(&image_cache_key(url, effects::screen_backdrop())));
        hero.set_backdrop(cached.clone().map(Image::from_rgba8).unwrap_or_default());
        hero.set_key(info.key.as_str().into());
        if cached.is_none()
            && let Some(url) = info.backdrop_urls.first().cloned()
        {
            let weak = app.as_weak();
            let key = info.key.clone();
            // Screen-sized: this decodes for every card the focus rests on.
            net::fetch_image(url, effects::screen_backdrop(), move |pixels| {
                let Some(pixels) = pixels else { return };
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    let Some(app) = weak.upgrade() else { return };
                    let hero = app.global::<nova_ui::TvHero>();
                    // Focus moved on while this was loading.
                    if hero.get_key() == key.as_str() {
                        hero.set_backdrop(Image::from_rgba8(pixels));
                    }
                });
            });
        }
    }
}

pub(super) fn wire_tv_hero(app: &AppWindow, bridge: &Bridge) {
    let hero = app.global::<nova_ui::TvHero>();
    let b = bridge.clone();
    hero.on_focused(move |kind, index| b.tv_hero_focused(kind, index));
    hero.on_remember(|row, card| {
        ROW_MEMORY.with(|memory| memory.borrow_mut().insert(row, card));
    });
    hero.on_recall(|row| ROW_MEMORY.with(|memory| memory.borrow().get(&row).copied().unwrap_or(0)));
    app.global::<nova_ui::TvText>().on_drop_last(|text| {
        let mut text = text.to_string();
        text.pop();
        text.into()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hero_meta_skips_missing_parts_and_caps_genres() {
        let genres = ["Drama", " ", "Mystery", "Crime", "War"].map(String::from);
        assert_eq!(
            hero_meta("2021", "52 min", "8.4", &genres),
            "2021  ·  52 min  ·  ★ 8.4  ·  Drama · Mystery · Crime"
        );
        assert_eq!(hero_meta("", "", "", &[]), "");
        assert_eq!(hero_meta("2019", "", "", &[]), "2019");
    }
}
