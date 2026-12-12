//! Library categories that act as statuses ("Waiting for dub"). A category is
//! still stored on titles by name in `LibraryEntry::categories`, so builds
//! that predate this field keep reading it as an ordinary tag. The options
//! here only change how the Library groups and surfaces those titles.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, RwLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusCategory {
    /// The category name it applies to (`CacheSettings::categories`).
    pub name: String,
    /// Starting playback moves the title out of this status and back to the
    /// automatic one (Watching).
    pub leave_on_play: bool,
    /// Keep these titles out of Home rows and new-episode refreshes, like On
    /// Hold.
    pub hide_from_home: bool,
}

impl Default for StatusCategory {
    fn default() -> Self {
        Self {
            name: String::new(),
            leave_on_play: true,
            hide_from_home: true,
        }
    }
}

/// The resolved statuses for the active profile, in category order.
#[derive(Debug, Default)]
pub struct StatusSet {
    names: Vec<String>,
    hidden: HashSet<String>,
    leave_on_play: HashSet<String>,
}

impl StatusSet {
    /// Statuses that name an existing category, in the category list's order.
    pub fn resolve(categories: &[String], options: &[StatusCategory]) -> Self {
        let mut set = Self::default();
        for name in categories {
            let Some(option) = options.iter().find(|option| option.name == *name) else {
                continue;
            };
            set.names.push(name.clone());
            if option.hide_from_home {
                set.hidden.insert(name.clone());
            }
            if option.leave_on_play {
                set.leave_on_play.insert(name.clone());
            }
        }
        set
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|status| status == name)
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|status| status == name)
    }

    /// The status a title's categories put it in: the first status in
    /// category order, so a title synced with two statuses still lands in
    /// exactly one list.
    pub fn status_of<'a>(&self, categories: &'a [String]) -> Option<&'a str> {
        self.names.iter().find_map(|status| {
            categories
                .iter()
                .find(|category| *category == status)
                .map(String::as_str)
        })
    }

    /// Whether the title's status keeps it off Home and out of refreshes.
    pub fn hides(&self, categories: &[String]) -> bool {
        self.status_of(categories)
            .is_some_and(|status| self.hidden.contains(status))
    }

    pub fn leaves_on_play(&self, status: &str) -> bool {
        self.leave_on_play.contains(status)
    }
}

static ACTIVE: LazyLock<RwLock<Arc<StatusSet>>> =
    LazyLock::new(|| RwLock::new(Arc::new(StatusSet::default())));

/// The statuses of the active settings snapshot (see `set_cache_settings`).
pub fn active_status_set() -> Arc<StatusSet> {
    ACTIVE.read().unwrap().clone()
}

pub fn publish(categories: &[String], options: &[StatusCategory]) {
    let set = StatusSet::resolve(categories, options);
    *ACTIVE.write().unwrap() = Arc::new(set);
}

/// Bound synced input: at most one option per name, names that exist.
pub fn normalize(categories: &[String], options: &mut Vec<StatusCategory>) {
    let mut seen = HashSet::new();
    options.retain(|option| categories.contains(&option.name) && seen.insert(option.name.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(name: &str) -> StatusCategory {
        StatusCategory {
            name: name.into(),
            ..StatusCategory::default()
        }
    }

    #[test]
    fn first_status_in_category_order_wins() {
        let categories = vec!["Comfy".into(), "Waiting for dub".into(), "Later".into()];
        let set = StatusSet::resolve(&categories, &[option("Later"), option("Waiting for dub")]);
        assert_eq!(set.names(), ["Waiting for dub", "Later"]);
        let tagged = vec![
            "Later".to_string(),
            "Comfy".into(),
            "Waiting for dub".into(),
        ];
        assert_eq!(set.status_of(&tagged), Some("Waiting for dub"));
        assert_eq!(set.status_of(&["Comfy".to_string()]), None);
        assert!(set.hides(&tagged));
    }

    #[test]
    fn options_for_missing_categories_are_ignored() {
        let categories = vec!["Comfy".to_string()];
        let mut options = vec![option("Gone"), option("Comfy"), option("Comfy")];
        normalize(&categories, &mut options);
        assert_eq!(options, vec![option("Comfy")]);
        assert!(StatusSet::resolve(&categories, &[option("Gone")]).is_empty());
    }
}
