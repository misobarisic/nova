//! Recent searches.
use super::*;

impl Bridge {
    // Search history is deliberately local: it never enters the sync domains.
    pub(in crate::app) fn load_search_history(&self) {
        self.apply_search_history(&read_search_history());
    }

    pub(super) fn apply_search_history(&self, history: &[SearchHistoryEntry]) {
        if let Some(app) = self.app() {
            app.set_discover_search_history(
                Rc::new(VecModel::from(
                    history
                        .iter()
                        .map(|entry| SharedString::from(entry.query.as_str()))
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
            app.set_discover_search_history_contexts(
                Rc::new(VecModel::from(
                    history
                        .iter()
                        .map(|entry| SharedString::from(entry.caption.as_str()))
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
        }
    }

    pub(super) fn remember_search(&self, query: &str) {
        let entry = {
            let state = self.shared.lock().unwrap();
            SearchHistoryEntry::new(query, &state.search_filters, &state.installed)
        };
        let mut history = read_search_history();
        remember_search_entry(&mut history, entry);
        background_json::write("discover:search_history:v2", &history);
        self.apply_search_history(&history);
    }

    pub(in crate::app) fn replay_search_history(&self, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(entry) = read_search_history().get(index).cloned() else {
            return;
        };
        {
            let mut state = self.shared.lock().unwrap();
            state.search_filters = restore_search_context(&entry.context, &state.installed);
        }
        self.apply_search_filters_to_ui();
        if let Some(app) = self.app() {
            app.set_search_text(entry.query.clone().into());
        }
        self.submit_search(&entry.query);
    }

    pub(in crate::app) fn clear_search_history(&self) {
        let history = Vec::<SearchHistoryEntry>::new();
        // An explicit empty v2 list prevents legacy entries reappearing.
        background_json::write("discover:search_history:v2", &history);
        write_json("discover:search_history", &Vec::<String>::new());
        self.apply_search_history(&history);
    }

    pub(in crate::app) fn remove_search_history_item_at(&self, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let mut history = read_search_history();
        if index >= history.len() {
            return;
        }
        history.remove(index);
        background_json::write("discover:search_history:v2", &history);
        self.apply_search_history(&history);
    }

    pub(in crate::app) fn remove_search_history_item(&self, query: &str) {
        let mut history = read_search_history();
        history.retain(|entry| entry.query != query);
        background_json::write("discover:search_history:v2", &history);
        self.apply_search_history(&history);
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct SearchHistoryContext {
    pub(super) addon_url: String,
    pub(super) type_: String,
    pub(super) catalog: Option<(String, String, String)>,
    pub(super) genre: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SearchHistoryEntry {
    pub(super) query: String,
    #[serde(default)]
    pub(super) context: SearchHistoryContext,
    #[serde(default)]
    pub(super) caption: String,
}

impl SearchHistoryEntry {
    pub(super) fn new(query: &str, filters: &SearchFilters, installed: &[Installed]) -> Self {
        let context = SearchHistoryContext {
            addon_url: filters.addon_url.clone(),
            type_: filters.type_.clone(),
            catalog: filters.catalog.as_ref().map(|source| {
                (
                    source.addon_url.clone(),
                    source.type_.clone(),
                    source.catalog_id.clone(),
                )
            }),
            genre: filters.genre.clone(),
        };
        let owner = filters
            .catalog
            .as_ref()
            .map_or(filters.addon_url.as_str(), |source| {
                source.addon_url.as_str()
            });
        let mut labels = vec![
            installed
                .iter()
                .find(|addon| addon.url == owner)
                .map_or_else(
                    || text::tr("All addons").to_string(),
                    |addon| addon.label.clone(),
                ),
        ];
        if !filters.type_.is_empty() {
            labels.push(filters.type_.clone());
        }
        if let Some(source) = &filters.catalog {
            let name = installed
                .iter()
                .find(|addon| addon.url == source.addon_url)
                .and_then(|addon| {
                    addon.manifest.catalogs.iter().find(|catalog| {
                        catalog.type_ == source.type_ && catalog.id == source.catalog_id
                    })
                })
                .map(|catalog| {
                    if catalog.name.is_empty() {
                        &catalog.id
                    } else {
                        &catalog.name
                    }
                });
            labels.push(name.unwrap_or(&source.catalog_id).clone());
        }
        if !filters.genre.is_empty() {
            labels.push(filters.genre.clone());
        }
        Self {
            query: query.trim().to_string(),
            context,
            caption: labels.join(" · "),
        }
    }
}

pub(super) fn restore_search_context(
    context: &SearchHistoryContext,
    installed: &[Installed],
) -> SearchFilters {
    let mut filters = SearchFilters {
        addon_url: context.addon_url.clone(),
        type_: context.type_.clone(),
        genre: context.genre.clone(),
        catalog: context
            .catalog
            .as_ref()
            .map(|(addon_url, type_, catalog_id)| SearchCatalogSource {
                addon_url: addon_url.clone(),
                type_: type_.clone(),
                catalog_id: catalog_id.clone(),
            }),
    };
    if let Some(source) = &filters.catalog {
        let targets = build_search_targets(installed);
        if !targets.iter().any(|target| target.source() == *source) {
            // A catalog selected under All addons still owns a precise addon.
            // Keep that owner when its catalog disappears instead of widening
            // immediately to unrelated providers.
            filters.addon_url = source.addon_url.clone();
            if filters.type_.is_empty() {
                filters.type_ = source.type_.clone();
            }
            filters.catalog = None;
        }
    }
    search_filter_options(installed, &mut filters, false);
    filters
}

pub(super) fn read_search_history() -> Vec<SearchHistoryEntry> {
    normalize_search_history(
        background_json::read::<Vec<SearchHistoryEntry>>("discover:search_history:v2"),
        || read_json::<Vec<String>>("discover:search_history").unwrap_or_default(),
    )
}

pub(super) fn normalize_search_history(
    current: Option<Vec<SearchHistoryEntry>>,
    legacy: impl FnOnce() -> Vec<String>,
) -> Vec<SearchHistoryEntry> {
    let stored = current.unwrap_or_else(|| {
        legacy()
            .into_iter()
            .map(|query| SearchHistoryEntry {
                query,
                context: SearchHistoryContext::default(),
                caption: text::tr("All addons").to_string(),
            })
            .collect()
    });
    let mut history = Vec::new();
    for entry in stored.into_iter().rev() {
        remember_search_entry(&mut history, entry);
    }
    history
}

pub(super) fn remember_search_entry(
    history: &mut Vec<SearchHistoryEntry>,
    mut entry: SearchHistoryEntry,
) {
    entry.query = entry.query.trim().to_string();
    if !(2..=256).contains(&entry.query.chars().count()) {
        return;
    }
    let key = entry.query.to_lowercase();
    history.retain(|old| old.query.to_lowercase() != key || old.context != entry.context);
    history.insert(0, entry);
    history.truncate(20);
}
