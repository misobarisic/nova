//! Viewing activity survives metadata refreshes: availability is not playback.
use super::*;

pub(crate) const VIEWING_ACTIVITY_KEY: &str = "viewing_activity:v1";
pub(crate) const NEW_EPISODES_FILTER: &str = "builtin:new_episodes";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ViewingPhase {
    Active,
    AwaitingReturn,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ViewingActivity {
    pub phase: ViewingPhase,
}

pub(crate) fn read_viewing_activity() -> HashMap<String, ViewingActivity> {
    read_json(VIEWING_ACTIVITY_KEY).unwrap_or_default()
}

/// Only in-scope scheduled releases surface automatically. Dateless episodes in scope still
/// resume when explicitly started, and a wholly watched dateless list completes.
pub(crate) fn available_completed(
    id: &str,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    today: i64,
) -> bool {
    if episodes.is_empty() {
        return false;
    }
    let policy = nova_config::progress::active_progress_policy(id);
    let watched = |v: &Video| {
        progress
            .get(&progress_map_key(id, &v.id))
            .is_some_and(|p| p.watched)
    };
    let available: Vec<_> = episodes
        .iter()
        .filter(|v| {
            policy.includes(&v.id, v.season) && episode_has_air_date(v) && episode_is_out(v, today)
        })
        .collect();
    let unfinished = episodes.iter().any(|v| {
        policy.includes(&v.id, v.season)
            && progress
                .get(&progress_map_key(id, &v.id))
                .is_some_and(|p| resumable_position(p.position_secs, p.duration_secs, p.watched))
    });
    !unfinished
        && if available.is_empty() {
            series_fully_watched(id, episodes, progress)
        } else {
            available.into_iter().all(watched)
        }
}

/// Movies have one native playback ID, independent of episode metadata.
/// Do not let another media type's episode records complete the movie.
pub(crate) fn library_title_completed(
    type_: &str,
    id: &str,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    today: i64,
) -> bool {
    if type_ == "movie" {
        progress
            .get(&progress_map_key(id, id))
            .is_some_and(|record| record.watched)
    } else {
        available_completed(id, episodes, progress, today)
    }
}

/// An account's status stays visible while cold metadata cannot establish
/// native playback. Local watches, explicit unwatches, resume and activity
/// always take priority over this non-authoritative display hint.
pub(crate) fn library_activity_bucket(
    entry: &LibraryEntry,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    activity: Option<&ViewingActivity>,
    today: i64,
) -> &'static str {
    let local = activity.is_some()
        || progress.values().any(|p| {
            p.series_id == entry.id
                && (entry.type_ != "movie" || p.episode_id == entry.id)
                && ((entry.type_ == "movie" && p.watched)
                    || p.unwatched_at_secs > 0
                    || p.updated_at_secs > 0
                    || p.play_count > 0
                    || p.position_secs >= RESUME_MIN_SECS
                    || p.history.as_ref().is_some_and(|h| h.played_at_secs > 0))
        });
    if entry.watch_status == WatchStatus::Auto
        && !local
        && let Some(status) = entry.imported_tracking_status
    {
        return match status {
            nova_tracking::ListStatus::Planning => "Plan to Watch",
            nova_tracking::ListStatus::Watching | nova_tracking::ListStatus::Repeating => {
                "Watching"
            }
            nova_tracking::ListStatus::Completed => "Completed",
            nova_tracking::ListStatus::OnHold => "On Hold",
            nova_tracking::ListStatus::Dropped => "Dropped",
        };
    }
    if entry.type_ == "movie" {
        if library_title_completed(&entry.type_, &entry.id, episodes, progress, today) {
            "Completed"
        } else if progress.contains_key(&progress_map_key(&entry.id, &entry.id)) {
            "Watching"
        } else {
            "Plan to Watch"
        }
    } else {
        activity_bucket(&entry.id, episodes, progress, activity, today)
    }
}

pub(crate) fn activity_bucket(
    id: &str,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    activity: Option<&ViewingActivity>,
    today: i64,
) -> &'static str {
    let policy = nova_config::progress::active_progress_policy(id);
    let excluded: HashSet<_> = episodes
        .iter()
        .filter(|v| !policy.includes(&v.id, v.season))
        .map(|v| v.id.as_str())
        .collect();
    let record_in_scope = |p: &EpisodeProgress| {
        p.series_id == id
            && !excluded.contains(p.episode_id.as_str())
            && policy.includes(&p.episode_id, None)
    };
    if available_completed(id, episodes, progress, today) {
        "Completed"
    } else if activity.is_some_and(|a| a.phase == ViewingPhase::AwaitingReturn)
        && !progress.values().any(|p| {
            record_in_scope(p) && resumable_position(p.position_secs, p.duration_secs, p.watched)
        })
    {
        // Missing coverage or a future-only response cannot reactivate a
        // completed viewing run. The durable checkpoint remains authoritative.
        if episodes.iter().any(|v| {
            policy.includes(&v.id, v.season)
                && episode_has_air_date(v)
                && episode_is_out(v, today)
                && !progress
                    .get(&progress_map_key(id, &v.id))
                    .is_some_and(|p| p.watched)
        }) {
            "New episodes"
        } else {
            "Completed"
        }
    } else if progress.values().any(record_in_scope) {
        "Watching"
    } else {
        "Plan to Watch"
    }
}

/// Metadata can establish a missing checkpoint, but never activate viewing.
/// Only changed, meaningful progress (including explicit unwatch) does that.
pub(crate) fn reconcile_viewing_activity(
    activity: &mut HashMap<String, ViewingActivity>,
    entries: &[LibraryEntry],
    old: &HashMap<String, EpisodeProgress>,
    progress: &HashMap<String, EpisodeProgress>,
    episodes_for: impl Fn(&LibraryEntry) -> Vec<Video>,
    today: i64,
) {
    for entry in entries.iter().filter(|e| e.type_ != "movie") {
        let episodes = episodes_for(entry);
        let policy = nova_config::progress::active_progress_policy(&entry.id);
        let excluded: HashSet<_> = episodes
            .iter()
            .filter(|v| !policy.includes(&v.id, v.season))
            .map(|v| v.id.as_str())
            .collect();
        let complete = available_completed(&entry.id, &episodes, progress, today);
        let changed = progress.iter().any(|(key, p)| {
            p.series_id == entry.id
                && !excluded.contains(p.episode_id.as_str())
                && policy.includes(&p.episode_id, None)
                && (p.watched || p.position_secs >= RESUME_MIN_SECS || p.unwatched_at_secs > 0)
                && old.get(key).is_none_or(|previous| {
                    previous.watched != p.watched
                        || previous.position_secs != p.position_secs
                        || previous.unwatched_at_secs != p.unwatched_at_secs
                })
        });
        if complete || changed {
            activity.insert(
                entry.id.clone(),
                ViewingActivity {
                    phase: if complete {
                        ViewingPhase::AwaitingReturn
                    } else {
                        ViewingPhase::Active
                    },
                },
            );
        }
    }
}

pub(crate) fn viewing_menu_action(
    entry: &LibraryEntry,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    activity: Option<&ViewingActivity>,
) -> i32 {
    if entry.type_ == "movie" || entry.watch_status != WatchStatus::Auto {
        return 0;
    }
    match activity_bucket(&entry.id, episodes, progress, activity, today_days()) {
        "New episodes" => 4,
        "Watching"
            if progress
                .values()
                .any(|p| p.series_id == entry.id && p.watched)
                && !progress.values().any(|p| {
                    p.series_id == entry.id
                        && resumable_position(p.position_secs, p.duration_secs, p.watched)
                }) =>
        {
            3
        }
        _ => 0,
    }
}

impl Bridge {
    pub(super) fn migrate_viewing_activity(&self) {
        if applying() {
            return;
        }
        let mut activity = read_viewing_activity();
        let before = activity.clone();
        // A received domain may not have been projected yet. Never let a
        // local migration replace a newer activity record waiting in the store.
        let known = known_activity();
        // Cache reads must stay outside Shared's lock. Only identities are
        // needed to preload metadata; neither full entries nor history are copied.
        let identities: Vec<_> = {
            let state = self.shared.lock().unwrap();
            state
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.type_ != "movie")
                .filter(|(_, entry)| match activity.get(&entry.id) {
                    Some(value) => value.phase == ViewingPhase::Active,
                    None => !known.contains(&entry.id),
                })
                .map(|(index, entry)| (index, entry.id.clone(), entry.type_.clone()))
                .collect()
        };
        let today = today_days();
        for (index, id, type_) in identities {
            // Keep addon JSON and episode lists transient instead of retaining
            // every show's metadata throughout a library-sized projection.
            let episodes = read_episodes_cache_for(&type_, &id).unwrap_or_default();
            let complete = {
                let state = self.shared.lock().unwrap();
                if !state
                    .entries
                    .get(index)
                    .is_some_and(|entry| entry.id == id && entry.type_ == type_)
                {
                    continue;
                }
                // Account-list checkpoints cannot create a local viewing run
                // merely because later metadata proves every imported episode.
                if state
                    .progress
                    .values()
                    .filter(|p| p.series_id == id)
                    .all(tracking::imported_watch)
                {
                    continue;
                }
                // Migration compares history with itself, so it can establish
                // completion but must never treat existing playback as new activity.
                available_completed(&id, &episodes, &state.progress, today)
            };
            if complete {
                activity.insert(
                    id,
                    ViewingActivity {
                        phase: ViewingPhase::AwaitingReturn,
                    },
                );
            }
        }
        if activity != before {
            write_json(VIEWING_ACTIVITY_KEY, &activity);
        }
    }
}

/// Mark the shows whose available episodes are all watched as waiting for more,
/// and return them. `known` ids have a synced record that is not projected yet.
pub(super) fn add_completed_activity(
    entries: &[LibraryEntry],
    progress: &HashMap<String, EpisodeProgress>,
    known: &HashSet<String>,
    activity: &mut HashMap<String, ViewingActivity>,
    episodes: impl Fn(&str, &str) -> Arc<Vec<Video>>,
) -> Vec<String> {
    let today = today_days();
    // Shows with playback of their own; imported marks start no viewing run.
    let played: HashSet<&str> = progress
        .values()
        .filter(|row| !tracking::imported_watch(row))
        .map(|row| row.series_id.as_str())
        .collect();
    let mut completed = Vec::new();
    for entry in entries.iter().filter(|entry| entry.type_ != "movie") {
        let open = match activity.get(&entry.id) {
            Some(value) => value.phase == ViewingPhase::Active,
            None => !known.contains(&entry.id),
        };
        if !open || !played.contains(entry.id.as_str()) {
            continue;
        }
        let episodes = episodes(&entry.type_, &entry.id);
        if available_completed(&entry.id, &episodes, progress, today) {
            activity.insert(
                entry.id.clone(),
                ViewingActivity {
                    phase: ViewingPhase::AwaitingReturn,
                },
            );
            completed.push(entry.id.clone());
        }
    }
    completed
}

/// Ids that have a synced viewing record, projected or not.
pub(super) fn known_activity() -> HashSet<String> {
    nova_sync::local_store()
        .ok()
        .map(|store| {
            store
                .lock()
                .unwrap()
                .records(&sync::profile_domain(DOMAIN_VIEWING_ACTIVITY))
                .into_iter()
                .map(|(id, _)| id)
                .collect()
        })
        .unwrap_or_default()
}

impl Bridge {
    /// Save what `add_completed_activity` found on a worker. A record that
    /// arrived or changed meanwhile wins.
    pub(super) fn save_completed_activity(&self, completed: Vec<String>) {
        if completed.is_empty() || applying() {
            return;
        }
        let mut activity = read_viewing_activity();
        let known = known_activity();
        let mut changed = false;
        for id in completed {
            let open = match activity.get(&id) {
                Some(value) => value.phase == ViewingPhase::Active,
                None => !known.contains(&id),
            };
            if open {
                activity.insert(
                    id,
                    ViewingActivity {
                        phase: ViewingPhase::AwaitingReturn,
                    },
                );
                changed = true;
            }
        }
        if changed {
            write_json(VIEWING_ACTIVITY_KEY, &activity);
        }
    }
}

/// Detached activation migration. Metadata and storage are read in the durable
/// owner's context without acquiring a live session or accessing Slint.
pub(super) fn prepare_activation_activity(
    owner: &profiles::ProfileStore,
    entries: &[LibraryEntry],
    progress: &HashMap<String, EpisodeProgress>,
) -> nova_sync::Result<()> {
    owner.run(|| {
        let mut activity = read_viewing_activity();
        let before = activity.clone();
        let known: HashSet<_> = nova_sync::local_store()?
            .lock()
            .unwrap()
            .records(&owner.domain(DOMAIN_VIEWING_ACTIVITY))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        add_completed_activity(entries, progress, &known, &mut activity, |type_, id| {
            read_episodes_cache_for(type_, id)
                .unwrap_or_default()
                .into()
        });
        if activity != before {
            owner.persist_snapshot(
                VIEWING_ACTIVITY_KEY,
                &serde_json::to_string(&activity)?,
                false,
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episodes() -> Vec<Video> {
        (1..=3)
            .map(|number| Video {
                id: format!("e{number}"),
                season: Some(1),
                episode: Some(number),
                released: Some(format!("2024-01-0{number}")),
                ..Default::default()
            })
            .collect()
    }

    fn progress(episode: &str, position: f64, watched: bool) -> EpisodeProgress {
        EpisodeProgress {
            series_id: "s".into(),
            episode_id: episode.into(),
            position_secs: position,
            duration_secs: 1000.0,
            watched,
            ..Default::default()
        }
    }

    fn reconcile(
        activity: &mut HashMap<String, ViewingActivity>,
        old: &HashMap<String, EpisodeProgress>,
        map: &HashMap<String, EpisodeProgress>,
        episodes: &[Video],
        today: i64,
    ) {
        let entry = serde_json::from_value(serde_json::json!({
            "id": "s", "type_": "series", "name": "Show"
        }))
        .unwrap();
        reconcile_viewing_activity(activity, &[entry], old, map, |_| episodes.to_vec(), today);
    }

    #[test]
    fn returning_show_waits_until_viewing_resumes_and_stays_active_through_backlog() {
        let episodes = episodes();
        let first_day = iso_days("2024-01-01").unwrap();
        let release_day = iso_days("2024-01-03").unwrap();
        let mut map = HashMap::from([(progress_map_key("s", "e1"), progress("e1", 1000.0, true))]);
        let mut activity = HashMap::new();
        reconcile(&mut activity, &HashMap::new(), &map, &episodes, first_day);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), first_day),
            "Completed"
        );

        // A restart and a release-date boundary preserve the viewing phase.
        let mut activity: HashMap<String, ViewingActivity> =
            serde_json::from_str(&serde_json::to_string(&activity).unwrap()).unwrap();
        reconcile(&mut activity, &map, &map, &episodes, release_day);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), release_day),
            "New episodes"
        );

        let old = map.clone();
        map.insert(progress_map_key("s", "e2"), progress("e2", 3.0, false));
        reconcile(&mut activity, &old, &map, &episodes, release_day);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), release_day),
            "New episodes"
        );

        let old = map.clone();
        map.get_mut(&progress_map_key("s", "e2"))
            .unwrap()
            .position_secs = RESUME_MIN_SECS;
        reconcile(&mut activity, &old, &map, &episodes, release_day);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), release_day),
            "Watching"
        );

        let old = map.clone();
        map.insert(progress_map_key("s", "e2"), progress("e2", 1000.0, true));
        reconcile(&mut activity, &old, &map, &episodes, release_day);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), release_day),
            "Watching"
        );
        let old = map.clone();
        map.insert(progress_map_key("s", "e3"), progress("e3", 1000.0, true));
        reconcile(&mut activity, &old, &map, &episodes, release_day);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), release_day),
            "Completed"
        );
        assert_eq!(activity["s"].phase, ViewingPhase::AwaitingReturn);
    }

    #[test]
    fn migration_never_guesses_that_an_existing_backlog_is_a_returning_show() {
        let episodes = episodes();
        let today = iso_days("2024-01-03").unwrap();
        let map = HashMap::from([(progress_map_key("s", "e1"), progress("e1", 1000.0, true))]);
        let mut activity = HashMap::new();
        reconcile(&mut activity, &map, &map, &episodes, today);
        assert!(activity.is_empty());
        assert_eq!(
            activity_bucket("s", &episodes, &map, None, today),
            "Watching"
        );
        assert_eq!(
            activity_bucket("s", &episodes, &HashMap::new(), None, today),
            "Plan to Watch"
        );
    }

    #[test]
    fn explicit_unwatch_reactivates_a_backlog_without_playback() {
        let episodes = &episodes()[..1];
        let today = iso_days("2024-01-03").unwrap();
        let old = HashMap::from([(progress_map_key("s", "e1"), progress("e1", 1000.0, true))]);
        let mut activity = HashMap::new();
        reconcile(&mut activity, &old, &old, episodes, today);
        let mut unwatched = progress("e1", 0.0, false);
        unwatched.unwatched_at_secs = 10;
        let map = HashMap::from([(progress_map_key("s", "e1"), unwatched)]);
        reconcile(&mut activity, &old, &map, episodes, today);
        assert_eq!(activity["s"].phase, ViewingPhase::Active);
        assert_eq!(
            activity_bucket("s", episodes, &map, activity.get("s"), today),
            "Watching"
        );
    }

    #[test]
    fn missing_metadata_retains_phase_and_dateless_extras_only_resume_when_started() {
        let mut episodes = episodes();
        episodes.truncate(1);
        episodes.push(Video {
            id: "extra".into(),
            ..Default::default()
        });
        let today = iso_days("2024-01-03").unwrap();
        let mut map = HashMap::from([(progress_map_key("s", "e1"), progress("e1", 1000.0, true))]);
        let mut activity = HashMap::new();
        reconcile(&mut activity, &map, &map, &episodes, today);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), today),
            "Completed"
        );
        reconcile(&mut activity, &map, &map, &[], today);
        assert_eq!(activity["s"].phase, ViewingPhase::AwaitingReturn);
        assert_eq!(
            activity_bucket("s", &[], &map, activity.get("s"), today),
            "Completed"
        );
        let future_only = vec![Video {
            id: "future".into(),
            released: Some("2999-01-01".into()),
            ..Default::default()
        }];
        assert_eq!(
            activity_bucket("s", &future_only, &map, activity.get("s"), today),
            "Completed"
        );
        let old = map.clone();
        map.insert(
            progress_map_key("s", "extra"),
            progress("extra", 20.0, false),
        );
        reconcile(&mut activity, &old, &map, &episodes, today);
        assert_eq!(
            activity_bucket("s", &episodes, &map, activity.get("s"), today),
            "Watching"
        );
    }
}

#[cfg(test)]
mod imported_status_tests {
    use super::*;
    #[test]
    fn cold_account_status_is_fallback_and_local_activity_overrides_it() {
        let mut entry: LibraryEntry = serde_json::from_value(serde_json::json!({"id":"mal:34","type_":"series","name":"Imported","imported_tracking_status":"completed"})).unwrap();
        assert_eq!(
            library_activity_bucket(&entry, &[], &HashMap::new(), None, 0),
            "Completed"
        );
        entry.imported_tracking_status = Some(nova_tracking::ListStatus::OnHold);
        assert_eq!(
            library_activity_bucket(&entry, &[], &HashMap::new(), None, 0),
            "On Hold"
        );
        entry.imported_tracking_status = Some(nova_tracking::ListStatus::Watching);
        assert_eq!(
            library_activity_bucket(&entry, &[], &HashMap::new(), None, 0),
            "Watching"
        );
        let progress = [(
            progress_map_key(&entry.id, "native-episode"),
            EpisodeProgress {
                series_id: entry.id.clone(),
                episode_id: "native-episode".into(),
                unwatched_at_secs: 5,
                ..Default::default()
            },
        )]
        .into();
        entry.imported_tracking_status = Some(nova_tracking::ListStatus::Completed);
        assert_eq!(
            library_activity_bucket(&entry, &[], &progress, None, 0),
            "Watching"
        );
        assert_eq!(
            library_activity_bucket(
                &entry,
                &[],
                &HashMap::new(),
                Some(&ViewingActivity {
                    phase: ViewingPhase::AwaitingReturn
                }),
                0
            ),
            "Completed"
        );
        let mut legacy = serde_json::to_value(&entry).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("imported_tracking_status");
        assert!(
            serde_json::from_value::<LibraryEntry>(legacy)
                .unwrap()
                .imported_tracking_status
                .is_none()
        );
    }
}
