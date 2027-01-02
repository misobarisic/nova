//! Search scopes and filters.
use super::*;

impl Bridge {
    pub(in crate::app) fn activate_search_filters(&self) {
        let Some(app) = self.app() else { return };
        if !app.get_discover_search_filters_open() {
            self.apply_search_filters_to_ui();
            app.set_discover_search_filters_open(true);
        }
    }

    /// Picker indices belong to the temporary search models, never to the
    /// browse selectors. Catalogs retain their addon/type/ID identity even
    /// when display prefixes are hidden or two sources have the same name.
    pub(in crate::app) fn pick_search_filter(&self, kind: i32, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        self.activate_search_filters();
        let changed = {
            let mut state = self.shared.lock().unwrap();
            let previous = state.search_filters.clone();
            let options = current_search_filter_options(&mut state);
            let filters = &mut state.search_filters;
            match kind {
                0 if index <= options.addons.len() => {
                    let value = index
                        .checked_sub(1)
                        .map_or_else(String::new, |i| options.addons[i].0.clone());
                    if filters.addon_url != value {
                        filters.addon_url = value;
                        filters.catalog = None;
                        filters.genre.clear();
                    }
                }
                1 if index <= options.types.len() => {
                    let value = index
                        .checked_sub(1)
                        .map_or_else(String::new, |i| options.types[i].clone());
                    if filters.type_ != value {
                        filters.type_ = value;
                        filters.catalog = None;
                        filters.genre.clear();
                    }
                }
                2 if index <= options.catalogs.len() => {
                    let value = index
                        .checked_sub(1)
                        .map(|i| options.catalogs[i].source.clone());
                    if filters.catalog != value {
                        filters.catalog = value;
                        filters.genre.clear();
                    }
                }
                3 if index <= options.genres.len() => {
                    filters.genre = index
                        .checked_sub(1)
                        .map_or_else(String::new, |i| options.genres[i].clone());
                }
                _ => return,
            }
            *filters != previous
        };
        self.apply_search_filters_to_ui();
        if changed && let Some(app) = self.app() {
            self.start_search(&app.get_search_text(), false);
        }
    }

    pub(super) fn apply_search_filters_to_ui(&self) {
        let Some(app) = self.app() else { return };
        let (options, indices) = {
            let mut state = self.shared.lock().unwrap();
            let options = current_search_filter_options(&mut state);
            let filters = &state.search_filters;
            let indices = [
                options
                    .addons
                    .iter()
                    .position(|(url, _)| url == &filters.addon_url),
                options
                    .types
                    .iter()
                    .position(|type_| type_ == &filters.type_),
                options
                    .catalogs
                    .iter()
                    .position(|catalog| Some(&catalog.source) == filters.catalog.as_ref()),
                options
                    .genres
                    .iter()
                    .position(|genre| genre == &filters.genre),
            ]
            .map(|index| index.map_or(0, |index| (index + 1) as i32));
            (options, indices)
        };
        app.set_search_addon_names(search_filter_model(
            "All addons",
            options.addons.into_iter().map(|(_, label)| label),
        ));
        app.set_search_type_names(search_filter_model("All types", options.types));
        app.set_search_catalog_names(search_filter_model(
            "All catalogs",
            options.catalogs.iter().map(|catalog| catalog.name.clone()),
        ));
        app.set_search_catalog_labels(search_filter_model(
            "All catalogs",
            options.catalogs.into_iter().map(|catalog| catalog.label),
        ));
        app.set_search_genre_names(search_filter_model("All genres", options.genres));
        app.set_search_addon_combo_idx(indices[0]);
        app.set_search_type_combo_idx(indices[1]);
        app.set_search_catalog_combo_idx(indices[2]);
        app.set_search_genre_combo_idx(indices[3]);
    }

    /// Addon changes can remove a selected source or introduce new search
    /// catalogs. Rebuild this session's choices and reject old replies before
    /// querying the revised set; unrelated browse changes keep search intact.
    pub(in crate::app) fn refresh_search_filters(&self) {
        self.apply_search_filters_to_ui();
        let Some(app) = self.app() else { return };
        if !app.get_discover_search_filters_open() {
            return;
        }
        let changed = {
            let state = self.shared.lock().unwrap();
            let targets = filtered_search_targets(&state.installed, &state.search_filters);
            targets.len() != state.search_targets.len()
                || !targets
                    .iter()
                    .zip(&state.search_targets)
                    .all(|(next, old)| {
                        next.source() == old.source()
                            && next.genre == old.genre
                            && next.supports_skip == old.supports_skip
                    })
        };
        if changed && app.get_search_text().trim().chars().count() >= 2 {
            self.start_search(&app.get_search_text(), false);
        }
    }
}

/// The numbers beside the places to search; none before there is a query.
/// `local` and `remote`: this query's own results are in `counts`.
pub(super) fn set_search_scope_counts(
    app: &AppWindow,
    query: &str,
    counts: [i32; 6],
    local: bool,
    remote: bool,
) {
    fn set<T: Clone + PartialEq + 'static>(
        old: slint::ModelRc<T>,
        new: &[T],
        set: impl FnOnce(slint::ModelRc<T>),
    ) {
        if !old.iter().eq(new.iter().cloned()) {
            set(Rc::new(VecModel::from(new.to_vec())).into());
        }
    }
    let bridge = app.global::<nova_ui::DiscoverBridge>();
    let old = bridge.get_search_scope_counts();
    let (counts, stale) = if query.trim().chars().count() >= 2 {
        let shown: Vec<i32> = old.iter().collect();
        let (counts, stale) = settled_scope_counts(&shown, counts, local, remote);
        (counts.to_vec(), stale.to_vec())
    } else {
        Default::default()
    };
    set(old, &counts, |model| bridge.set_search_scope_counts(model));
    set(bridge.get_search_scope_stale(), &stale, |model| {
        bridge.set_search_scope_stale(model)
    });
}

/// `new` where its results are in, else the number `shown` so far (-1: none
/// yet), marked as an earlier query's. In the order of the scopes: all,
/// catalogs, then four kinds of local results.
pub(super) fn settled_scope_counts(
    shown: &[i32],
    new: [i32; 6],
    local: bool,
    remote: bool,
) -> ([i32; 6], [bool; 6]) {
    let ready = [local && remote, remote, local, local, local, local];
    let counts = std::array::from_fn(|scope| {
        if ready[scope] {
            new[scope]
        } else {
            shown.get(scope).copied().unwrap_or(-1)
        }
    });
    (counts, ready.map(|ready| !ready))
}

pub(super) struct SearchCatalogOption {
    pub(super) source: SearchCatalogSource,
    pub(super) name: String,
    pub(super) label: String,
}

pub(super) struct SearchFilterOptions {
    pub(super) addons: Vec<(String, String)>,
    pub(super) types: Vec<String>,
    pub(super) catalogs: Vec<SearchCatalogOption>,
    pub(super) genres: Vec<String>,
}

fn current_search_filter_options(state: &mut Shared) -> SearchFilterOptions {
    search_filter_options(
        &state.installed,
        &mut state.search_filters,
        state.cache_settings.discover_catalog_addon_names,
    )
}

pub(super) fn search_filter_options(
    installed: &[Installed],
    filters: &mut SearchFilters,
    show_addon_names: bool,
) -> SearchFilterOptions {
    let targets = build_search_targets(installed);
    let addons: Vec<(String, String)> = installed
        .iter()
        .filter(|addon| targets.iter().any(|target| target.addon_url == addon.url))
        .map(|addon| (addon.url.clone(), addon.label.clone()))
        .collect();
    if !filters.addon_url.is_empty() && !addons.iter().any(|(url, _)| url == &filters.addon_url) {
        *filters = SearchFilters::default();
    }

    let mut types = Vec::new();
    for target in &targets {
        if (filters.addon_url.is_empty() || target.addon_url == filters.addon_url)
            && !types.contains(&target.type_)
        {
            types.push(target.type_.clone());
        }
    }
    if !filters.type_.is_empty() && !types.contains(&filters.type_) {
        filters.type_.clear();
        filters.catalog = None;
    }

    let scoped: Vec<&SearchTarget> = targets
        .iter()
        .filter(|target| {
            (filters.addon_url.is_empty() || target.addon_url == filters.addon_url)
                && (filters.type_.is_empty() || target.type_ == filters.type_)
        })
        .collect();
    let catalogs: Vec<SearchCatalogOption> = scoped
        .iter()
        .filter_map(|target| {
            let addon = installed
                .iter()
                .find(|addon| addon.url == target.addon_url)?;
            let catalog = addon.manifest.catalogs.iter().find(|catalog| {
                catalog.supports_extra("search")
                    && catalog.type_ == target.type_
                    && catalog.id == target.catalog_id
            })?;
            let mut label = if catalog.name.is_empty() {
                catalog.id.clone()
            } else {
                catalog.name.clone()
            };
            if addon
                .manifest
                .catalogs
                .iter()
                .filter(|other| {
                    other.type_ == catalog.type_
                        && other.name == catalog.name
                        && other.supports_extra("search")
                })
                .count()
                > 1
            {
                label = format!("{label} ({})", catalog.id);
            }
            if filters.type_.is_empty() {
                label = format!("{label} ({})", catalog.type_);
            }
            let name = if filters.addon_url.is_empty() {
                format!("{} — {label}", addon.label)
            } else {
                label.clone()
            };
            if show_addon_names {
                label = name.clone();
            }
            Some(SearchCatalogOption {
                source: target.source(),
                name,
                label,
            })
        })
        .collect();
    if filters
        .catalog
        .as_ref()
        .is_some_and(|source| !catalogs.iter().any(|catalog| &catalog.source == source))
    {
        filters.catalog = None;
    }

    let mut genres = Vec::new();
    for target in scoped {
        if filters
            .catalog
            .as_ref()
            .is_none_or(|source| *source == target.source())
        {
            for genre in &target.genre_options {
                if !genres.contains(genre) {
                    genres.push(genre.clone());
                }
            }
        }
    }
    if !filters.genre.is_empty() && !genres.contains(&filters.genre) {
        filters.genre.clear();
    }
    SearchFilterOptions {
        addons,
        types,
        catalogs,
        genres,
    }
}

fn search_filter_model(
    all_label: &'static str,
    choices: impl IntoIterator<Item = String>,
) -> slint::ModelRc<SharedString> {
    Rc::new(VecModel::from(
        std::iter::once(SharedString::from(text::tr(all_label)))
            .chain(choices.into_iter().map(SharedString::from))
            .collect::<Vec<_>>(),
    ))
    .into()
}

pub(super) fn filtered_search_targets(
    installed: &[Installed],
    filters: &SearchFilters,
) -> Vec<SearchTarget> {
    build_search_targets(installed)
        .into_iter()
        .filter_map(|mut target| {
            if (!filters.addon_url.is_empty() && filters.addon_url != target.addon_url)
                || (!filters.type_.is_empty() && filters.type_ != target.type_)
                || filters
                    .catalog
                    .as_ref()
                    .is_some_and(|source| *source != target.source())
                || (!filters.genre.is_empty() && !target.genre_options.contains(&filters.genre))
            {
                return None;
            }
            target.genre = filters.genre.clone();
            Some(target)
        })
        .collect()
}

pub(super) fn build_search_targets(installed: &[Installed]) -> Vec<SearchTarget> {
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for addon in installed
        .iter()
        .filter(|addon| addon.enabled && addon.available)
    {
        if Addon::new(&addon.url).is_err() {
            continue;
        }
        for catalog in &addon.manifest.catalogs {
            if !addon
                .manifest
                .search_catalogs(&catalog.type_)
                .any(|c| c.id == catalog.id)
                || !seen.insert((addon.url.clone(), catalog.type_.clone(), catalog.id.clone()))
            {
                continue;
            }
            targets.push(SearchTarget {
                addon_url: addon.url.clone(),
                type_: catalog.type_.clone(),
                catalog_id: catalog.id.clone(),
                genre_options: catalog_genres(catalog),
                genre: String::new(),
                supports_skip: catalog.supports_extra("skip"),
                next_skip: 0,
                exhausted: false,
                page_fingerprints: HashSet::new(),
                results: Arc::default(),
            });
        }
    }
    targets
}
