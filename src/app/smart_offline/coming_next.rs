//! "Coming next": what Smart downloads fetches for the current profile, and
//! why something waits. Episode lists are read on the reconcile worker; the
//! rows are put together from them and the jobs without touching the disk.
use super::*;
use crate::app::downloads::TransferUpdate;
use crate::app::home::{civil_from_days, weekday_monday0};
use crate::download::DownloadPhase;
use nova_ui_shared::{OfflineBridge, SmartNextRow, SmartOfflineRow};

const NOW: i32 = 0;
const IN_LINE: i32 = 1;
const AFTER_ONE: i32 = 2;
const NOT_OUT: i32 = 3;

/// What a row's button does.
const PAUSE: i32 = 1;
const RESUME: i32 = 2;
const CHOOSE: i32 = 3;
const RETRY: i32 = 4;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Wanted {
    id: String,
    label: String,
}

/// What one rule looks forward to, from its cached episode list.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Plan {
    /// The episodes to keep ready, in order.
    wanted: Vec<Wanted>,
    /// The one that follows once one of them is watched.
    after: Option<String>,
    /// The next one still to be released, and its day.
    dated: Option<(String, i64)>,
    poster_url: String,
}

/// Why an episode without a download waits, and what helps.
#[derive(Clone, Debug, PartialEq)]
struct Held {
    text: String,
    action: i32,
}

/// A rule with everything its rows need.
#[derive(Clone)]
pub(super) struct Rule {
    key: String,
    policy: Policy,
    plan: Plan,
    /// By episode id.
    held: HashMap<String, Held>,
    poster_url: String,
}

/// Asks for a source, whichever way it is put.
fn wants_choice(message: &str) -> bool {
    message.contains("Choose") || message.contains("choose")
}

/// What the last check left behind for each wanted episode.
fn held(own: &Owner, plan: &Plan, device: &DevicePolicy) -> HashMap<String, Held> {
    let signature =
        serde_json::to_string(&plan.wanted.iter().map(|w| &w.id).collect::<Vec<_>>()).unwrap();
    let notice = NOTICES
        .lock()
        .unwrap()
        .get(&serde_json::to_string(own).unwrap())
        .filter(|notice| UNAVAILABLE.contains(&notice.as_str()))
        .cloned();
    plan.wanted
        .iter()
        .filter_map(|wanted| {
            let held = if suppressed(device, own, &wanted.id, &signature) {
                Held {
                    text: text::tr("You removed it").into(),
                    action: RETRY,
                }
            } else {
                let message = device
                    .receipts
                    .get(&serde_json::to_string(&(own, &wanted.id)).unwrap())
                    .map(|receipt| receipt.message.clone())
                    .filter(|message| !message.is_empty())
                    .or_else(|| notice.clone())?;
                Held {
                    action: if wants_choice(&message) { CHOOSE } else { 0 },
                    text: text::tr(&message).into(),
                }
            };
            Some((wanted.id.clone(), held))
        })
        .collect()
}

/// Notices about the whole device rather than one episode.
const UNAVAILABLE: [&str; 1] = ["P2P downloads are disabled or unavailable."];

/// The rules last shown, for transfers that move between two refreshes.
#[derive(Clone, Default)]
struct Shown {
    enabled: bool,
    device: DevicePolicy,
    rules: Vec<Rule>,
}

static PLANS: LazyLock<Mutex<HashMap<String, BTreeMap<String, Plan>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SHOWN: LazyLock<Mutex<Shown>> = LazyLock::new(|| Mutex::new(Shown::default()));
static POSTERS_ASKED: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
const POSTER: ImageUse = ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE));

fn label(video: &Video) -> String {
    let episode = video.episode_number().unwrap_or_default();
    match video.season {
        Some(season) => format!("S{season} E{episode}"),
        None => format!("E{episode}"),
    }
}

fn plan(
    policy: &Policy,
    videos: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
    today: i64,
) -> Plan {
    let mut next = frontier(
        videos,
        progress,
        &policy.title_id,
        policy.keep_count.saturating_add(1),
        policy.include_specials,
        today,
    );
    let after = (next.len() > usize::from(policy.keep_count))
        .then(|| next.pop())
        .flatten()
        .map(|video| label(&video));
    // Behind a backlog a release date says nothing about what comes next.
    let dated = if after.is_some() {
        None
    } else {
        videos
            .iter()
            .filter(|video| {
                video.episode_number().is_some_and(|episode| episode > 0)
                    && (policy.include_specials || video.season != Some(0))
            })
            .filter_map(|video| {
                let day = video.released.as_deref().and_then(iso_days)?;
                (day > today).then_some((day, video))
            })
            .min_by_key(|(day, video)| (*day, video.season, video.episode_number()))
            .map(|(day, video)| (label(video), day))
    };
    Plan {
        wanted: next
            .iter()
            .map(|video| Wanted {
                id: video.id.clone(),
                label: label(video),
            })
            .collect(),
        after,
        dated,
        poster_url: String::new(),
    }
}

/// Reads the episode lists of a profile's running rules. For workers.
pub(super) fn read_plans(store: &profiles::ProfileStore) {
    let Ok(policies) = read_policies(store) else {
        return;
    };
    let progress: HashMap<String, EpisodeProgress> = store
        .read("episode_progress")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let today = today_days();
    let plans = policies
        .into_iter()
        .filter(|(_, policy)| policy.enabled)
        .map(|(key, policy)| {
            let (videos, poster_url) = store.run(|| {
                (
                    read_episodes_cache_for(&policy.media_type, &policy.title_id)
                        .unwrap_or_default(),
                    detail::read_meta_header_for(&policy.media_type, &policy.title_id)
                        .map(|header| header.poster_url)
                        .unwrap_or_default(),
                )
            });
            let plan = Plan {
                poster_url,
                ..plan(&policy, &videos, &progress, today)
            };
            (key, plan)
        })
        .collect();
    PLANS.lock().unwrap().insert(store.id().to_owned(), plans);
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Next {
    group: i32,
    policy: String,
    job: String,
    title: String,
    episode: String,
    detail: String,
    progress: f32,
    action: i32,
    day: i64,
}

impl Rule {
    fn without_source(&self) -> bool {
        self.policy.preference.is_none() || self.policy.source_owner.is_empty()
    }

    /// Off rules need nothing. Of the others, those that cannot go on before
    /// a source is chosen; a found download answers an old complaint.
    fn needs_source(&self, jobs: &[DownloadJob]) -> bool {
        self.policy.enabled
            && (self.without_source()
                || self.held.iter().any(|(episode, held)| {
                    held.action == CHOOSE && self.job(jobs, episode).is_none()
                }))
    }

    /// The episode's download; a finished copy wins over one still going.
    fn job<'a>(&self, jobs: &'a [DownloadJob], episode: &str) -> Option<&'a DownloadJob> {
        jobs.iter()
            .filter(|job| {
                job.media_type == self.policy.media_type
                    && job.media_id == self.policy.title_id
                    && job.request_id == episode
            })
            .max_by_key(|job| job.phase == DownloadPhase::Completed)
    }

    fn next(&self, group: i32, episode: &str, detail: String) -> Next {
        Next {
            group,
            policy: self.key.clone(),
            title: self.policy.title.clone(),
            episode: episode.to_owned(),
            detail,
            ..Default::default()
        }
    }
}

/// Everything to come, by group. `waiting` holds all automatic downloads back.
fn coming_next(rules: &[Rule], jobs: &[DownloadJob], waiting: Option<PauseReason>) -> Vec<Next> {
    let mut rows = Vec::new();
    let mut running = None;
    for rule in rules.iter().filter(|rule| rule.policy.enabled) {
        for wanted in &rule.plan.wanted {
            if let Some(job) = rule.job(jobs, &wanted.id).filter(|job| {
                matches!(
                    job.phase,
                    DownloadPhase::Downloading | DownloadPhase::Resolving
                )
            }) {
                running.get_or_insert_with(|| wanted.label.clone());
                rows.push(Next {
                    job: job.id.clone(),
                    progress: DownloadCoordinator::progress_fraction(job),
                    action: PAUSE,
                    ..rule.next(NOW, &wanted.label, DownloadCoordinator::status_text(job))
                });
            }
        }
    }
    for rule in rules.iter().filter(|rule| rule.policy.enabled) {
        let plan = &rule.plan;
        let mut ready = 0;
        let mut asked = false;
        for wanted in &plan.wanted {
            let job = rule.job(jobs, &wanted.id);
            let queued = || match &running {
                Some(episode) => text::smart_next_after(episode),
                None => text::tr("Starts soon").into(),
            };
            let row = |detail| rule.next(IN_LINE, &wanted.label, detail);
            rows.push(match job.map(|job| (job, job.phase)) {
                Some((_, DownloadPhase::Completed)) => {
                    ready += 1;
                    continue;
                }
                Some((_, DownloadPhase::Downloading | DownloadPhase::Resolving)) => continue,
                Some((job, DownloadPhase::Queued)) => Next {
                    job: job.id.clone(),
                    ..row(queued())
                },
                Some((job, DownloadPhase::Paused)) => Next {
                    job: job.id.clone(),
                    action: if matches!(job.offline.pause_reason, None | Some(PauseReason::User)) {
                        RESUME
                    } else {
                        0
                    },
                    ..row(DownloadCoordinator::status_text(job))
                },
                Some((job, DownloadPhase::Failed)) => Next {
                    job: job.id.clone(),
                    action: RETRY,
                    ..row(text::tr("Download failed").into())
                },
                // One choice answers for all of the show's episodes.
                None if asked => continue,
                None if rule.without_source() => {
                    asked = true;
                    Next {
                        action: CHOOSE,
                        ..row(text::tr("Needs a source").into())
                    }
                }
                None => match (&waiting, rule.held.get(&wanted.id)) {
                    (Some(reason), _) => row(text::tr(pause_text(reason.clone())).into()),
                    (None, Some(held)) => Next {
                        action: held.action,
                        ..row(held.text.clone())
                    },
                    (None, None) => row(queued()),
                },
            });
        }
        let full = ready > 0 && ready == plan.wanted.len();
        if let Some(after) = plan.after.as_ref().filter(|_| full) {
            rows.push(rule.next(
                AFTER_ONE,
                after,
                text::smart_next_when_watched(&plan.wanted[0].label),
            ));
        }
        if let Some((episode, day)) = &plan.dated {
            let (_, month, date) = civil_from_days(*day);
            rows.push(Next {
                day: *day,
                ..rule.next(
                    NOT_OUT,
                    episode,
                    text::smart_next_out(&text::stats_long_day(weekday_monday0(*day), date, month)),
                )
            });
        }
    }
    rows.sort_by_key(|row| (row.group, row.day));
    rows
}

/// What a rule waits for, in one line of the Shows list.
fn rule_line(rule: &Rule, rows: &[SmartNextRow]) -> String {
    if !rule.policy.enabled {
        return String::new();
    }
    if rule.without_source() {
        return text::tr("Needs a source").into();
    }
    rows.iter()
        .find(|row| row.policy == rule.key.as_str() && row.group != NOW)
        .map(|row| text::smart_rule_next(row.group, &row.episode, &row.detail))
        .unwrap_or_else(|| {
            if rule.plan.dated.is_none() && rule.plan.after.is_none() {
                text::tr("No new episode has a date yet").into()
            } else {
                String::new()
            }
        })
}

fn show_row(rule: &Rule, jobs: &[DownloadJob], next: &[SmartNextRow]) -> SmartOfflineRow {
    let policy = &rule.policy;
    let mut ready = 0;
    let mut active = 0;
    for job in jobs
        .iter()
        .filter(|job| job.media_type == policy.media_type && job.media_id == policy.title_id)
    {
        match job.phase {
            DownloadPhase::Completed => {
                ready += usize::from(
                    job.artifact_path
                        .as_ref()
                        .is_some_and(|path| path.is_file()),
                );
            }
            DownloadPhase::Downloading | DownloadPhase::Resolving => active += 1,
            _ => {}
        }
    }
    let poster = poster_image(&rule.poster_url);
    SmartOfflineRow {
        id: rule.key.clone().into(),
        title: policy.title.clone().into(),
        enabled: policy.enabled,
        keep_count: i32::from(policy.keep_count),
        include_specials: policy.include_specials,
        cleanup: policy.cleanup_watched,
        source_ready: policy.preference.is_some(),
        status: if policy.enabled {
            text::smart_rule_status(policy.keep_count, ready, active).into()
        } else {
            text::tr("Off").into()
        },
        needs_source: rule.needs_source(jobs),
        next: rule_line(rule, next).into(),
        has_poster: poster.size().width > 0,
        poster,
    }
}

/// Moves the running rows between two refreshes.
pub(in crate::app) fn advance_coming_next(app: &AppWindow, transfers: &[TransferUpdate]) {
    let model = app.global::<OfflineBridge>().get_next_rows();
    for (index, mut row) in model.iter().enumerate() {
        if row.group != NOW {
            break;
        }
        if let Some(update) = transfers
            .iter()
            .find(|update| row.job == update.id.as_str())
            .filter(|update| update.phase == DownloadPhase::Downloading)
        {
            row.detail = update.status_text().into();
            row.progress = update.progress_fraction();
            model.set_row_data(index, row);
        }
    }
}

impl Bridge {
    /// Takes over the rules of a refresh and shows what comes next.
    pub(super) fn set_smart_rules(
        &self,
        owner: &profiles::ProfileStore,
        policies: &BTreeMap<String, Policy>,
        device: &DevicePolicy,
    ) -> Vec<Rule> {
        let plans = PLANS
            .lock()
            .unwrap()
            .get(owner.id())
            .cloned()
            .unwrap_or_default();
        let posters: HashMap<_, _> = {
            let state = self.shared.lock().unwrap();
            state
                .entries
                .iter()
                .filter(|entry| !entry.poster_url.is_empty())
                .map(|entry| {
                    (
                        policy_key(&entry.type_, &entry.id),
                        entry.poster_url.clone(),
                    )
                })
                .filter(|(key, _)| policies.contains_key(key))
                .collect()
        };
        let policy_snapshot = profile_policy::TitlePolicySnapshot::capture(owner);
        let rules: Vec<_> = policies
            .iter()
            .filter(|(_, policy)| {
                policy_snapshot
                    .as_ref()
                    .is_ok_and(|allowed| allowed.allows(&policy.media_type, &policy.title_id))
            })
            .map(|(key, policy)| {
                let plan = plans.get(key).cloned().unwrap_or_default();
                let own = Owner {
                    profile: owner.id().into(),
                    policy: key.clone(),
                };
                Rule {
                    key: key.clone(),
                    policy: policy.clone(),
                    held: held(&own, &plan, device),
                    poster_url: posters
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| plan.poster_url.clone()),
                    plan,
                }
            })
            .collect();
        *SHOWN.lock().unwrap() = Shown {
            enabled: device.enabled_profiles.contains(owner.id()),
            device: device.clone(),
            rules: rules.clone(),
        };
        rules
    }

    /// The overview, "Coming next" and the shows for `jobs` as they are now.
    pub(in crate::app) fn show_coming_next(&self, app: &AppWindow, jobs: &[DownloadJob]) {
        let shown = SHOWN.lock().unwrap().clone();
        let bridge = app.global::<OfflineBridge>();
        let ledger = Ledger::from_jobs(jobs);
        let allowance = shown.device.allowance_bytes.max(1);
        let share = |bytes: u64| (bytes as f64 / allowance as f64).min(1.0) as f32;
        let budget = text::tr(pause_text(PauseReason::Budget));
        let full = ledger.automatic_bytes.saturating_add(ledger.outstanding) >= allowance
            || shown.rules.iter().any(|rule| {
                rule.policy.enabled
                    && rule.held.iter().any(|(episode, held)| {
                        held.text == budget && rule.job(jobs, episode).is_none()
                    })
            });
        let on = shown
            .rules
            .iter()
            .filter(|rule| rule.policy.enabled)
            .count();
        let sourceless = shown
            .rules
            .iter()
            .filter(|rule| rule.needs_source(jobs))
            .count();
        bridge.set_used(text::smart_used(ledger.automatic_bytes).into());
        bridge.set_used_of(text::smart_used_of(allowance).into());
        bridge.set_used_share(share(ledger.automatic_bytes));
        bridge.set_reserved_share(share(ledger.outstanding));
        bridge.set_overview(text::smart_overview(ledger.outstanding, on, sourceless, full).into());
        let next = if shown.enabled {
            coming_next(
                &shown.rules,
                jobs,
                shown.device.environmental_pause(environment()),
            )
        } else {
            Vec::new()
        };
        let line = next
            .iter()
            .filter(|row| row.group != NOW && row.action != CHOOSE)
            .chain(next.iter().filter(|row| row.group == NOW))
            .next()
            .map(|row| format!("{} {}", row.title, row.episode));
        bridge.set_next_line(
            if on == 0 {
                text::tr("Queues new episodes of shows you follow").to_owned()
            } else if !shown.enabled {
                text::tr("Off on this device").to_owned()
            } else {
                text::smart_next_line(line.as_deref(), sourceless)
            }
            .into(),
        );
        let poster_of: HashMap<_, _> = shown
            .rules
            .iter()
            .map(|rule| (rule.key.as_str(), rule.poster_url.as_str()))
            .collect();
        let rows: Vec<_> = next
            .into_iter()
            .map(|row| {
                let poster = poster_image(poster_of.get(row.policy.as_str()).unwrap_or(&""));
                SmartNextRow {
                    group: row.group,
                    has_poster: poster.size().width > 0,
                    poster,
                    policy: row.policy.into(),
                    job: row.job.into(),
                    title: row.title.into(),
                    episode: row.episode.into(),
                    detail: row.detail.into(),
                    progress: row.progress,
                    action: row.action,
                }
            })
            .collect();
        let shows = shown
            .rules
            .iter()
            .map(|rule| show_row(rule, jobs, &rows))
            .collect();
        if let Some(model) =
            settings::update_control_rows(bridge.get_rows(), shows, |old, new| old.id == new.id)
        {
            bridge.set_rows(model);
        }
        if let Some(model) =
            settings::update_control_rows(bridge.get_next_rows(), rows, |old, new| {
                old.group == new.group && old.policy == new.policy && old.episode == new.episode
            })
        {
            bridge.set_next_rows(model);
        }
    }

    /// A row's button, by what the row named rather than its place.
    pub(super) fn smart_next_action(&self, policy: &str, job: &str, action: i32) {
        match action {
            PAUSE | RESUME => self.downloads_page_action(job, 0),
            CHOOSE | RETRY => self.offline_action(policy, action),
            _ => {}
        }
    }

    /// Decodes the rules' posters once per visit, then fills the rows again.
    pub(super) fn load_smart_posters(&self, rules: &[Rule]) {
        let urls: Vec<_> = {
            let mut asked = POSTERS_ASKED.lock().unwrap();
            rules
                .iter()
                .map(|rule| &rule.poster_url)
                .filter(|url| !url.is_empty() && poster_image(url).size().width == 0)
                .filter(|url| asked.insert((*url).clone()))
                .cloned()
                .collect()
        };
        if urls.is_empty() {
            return;
        }
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let mut loaded = false;
            for url in urls {
                loaded |= display_pixels(&url, POSTER).is_some();
            }
            if loaded {
                let _ = profiles::invoke_from_event_loop(move || {
                    bridge.refresh_smart_offline_if_shown()
                });
            }
        });
    }
}

/// Failed pictures are tried again on the next visit.
pub(super) fn forget_posters() {
    POSTERS_ASKED.lock().unwrap().clear();
}

pub(super) fn poster_image(url: &str) -> Image {
    if url.is_empty() {
        return Image::default();
    }
    decoded_cache_get(&image_cache_key(url, POSTER))
        .map(Image::from_rgba8)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str, episode: u32, released: Option<&str>) -> Video {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": id, "season": 1, "episode": episode,
            "released": released.map(|day| format!("{day}T00:00:00.000Z")),
        }))
        .unwrap()
    }
    fn policy(keep: u8) -> Policy {
        Policy {
            media_type: "series".into(),
            title_id: "show".into(),
            title: "Show".into(),
            keep_count: keep,
            source_owner: "addon".into(),
            preference: Some(StreamPreference::default()),
            ..Default::default()
        }
    }
    fn rule(plan: Plan, policy: Policy) -> Rule {
        Rule {
            key: "rule".into(),
            policy,
            plan,
            held: HashMap::new(),
            poster_url: String::new(),
        }
    }
    fn job(id: &str, phase: DownloadPhase) -> DownloadJob {
        DownloadJob {
            id: format!("job-{id}"),
            media_type: "series".into(),
            media_id: "show".into(),
            request_id: id.into(),
            phase,
            ..Default::default()
        }
    }
    fn day(text: &str) -> i64 {
        iso_days(text).unwrap()
    }

    #[test]
    fn a_plan_names_the_kept_episodes_the_one_after_and_only_real_dates() {
        let today = day("2026-12-22");
        let videos = [
            video("a", 1, Some("2026-12-01")),
            video("b", 2, Some("2026-12-08")),
            video("c", 3, Some("2026-12-15")),
            video("d", 4, Some("2026-12-29")),
            video("e", 5, None),
        ];
        let of = |keep| plan(&policy(keep), &videos, &HashMap::new(), today);
        let backlog = of(2);
        assert_eq!(
            backlog
                .wanted
                .iter()
                .map(|w| w.label.as_str())
                .collect::<Vec<_>>(),
            ["S1 E1", "S1 E2"]
        );
        assert_eq!(backlog.after.as_deref(), Some("S1 E3"));
        assert_eq!(backlog.dated, None, "a backlog comes first");
        let caught_up = of(3);
        assert_eq!(caught_up.after, None);
        assert_eq!(caught_up.dated, Some(("S1 E4".into(), day("2026-12-29"))));
        assert_eq!(
            plan(&policy(3), &videos[4..], &HashMap::new(), today).dated,
            None
        );
    }

    #[test]
    fn rows_say_what_runs_what_waits_and_why() {
        text::with_thread_language(nova_config::Language::English, || {
            let today = day("2026-12-22");
            let videos: Vec<_> = (1..=4)
                .map(|n| video(&n.to_string(), n, Some("2026-12-01")))
                .collect();
            let rule_of = |keep| {
                rule(
                    plan(&policy(keep), &videos, &HashMap::new(), today),
                    policy(keep),
                )
            };
            let rows = coming_next(
                &[rule_of(3)],
                &[
                    job("1", DownloadPhase::Completed),
                    job("2", DownloadPhase::Downloading),
                ],
                None,
            );
            let short: Vec<_> = rows
                .iter()
                .map(|r| (r.group, r.episode.as_str(), r.action))
                .collect();
            assert_eq!(short, [(NOW, "S1 E2", PAUSE), (IN_LINE, "S1 E3", 0)]);
            assert_eq!(rows[1].detail, "Starts when S1 E2 is done");
            // All kept episodes are there: the next one waits for a watch.
            let done = [
                job("1", DownloadPhase::Completed),
                job("2", DownloadPhase::Completed),
            ];
            let rows = coming_next(&[rule_of(2)], &done, None);
            assert_eq!(rows.len(), 1);
            assert_eq!(
                (rows[0].group, rows[0].episode.as_str()),
                (AFTER_ONE, "S1 E3")
            );
            assert_eq!(rows[0].detail, "After you watch S1 E1");
            // What holds everything back is named; a missing source comes first.
            let rows = coming_next(&[rule_of(1)], &[], Some(PauseReason::Charging));
            assert_eq!(rows[0].detail, "Waiting for charging");
            let mut refused = rule_of(1);
            refused.held.insert(
                "1".into(),
                Held {
                    text: "No matching release — choose another source".into(),
                    action: CHOOSE,
                },
            );
            assert!(refused.needs_source(&[]));
            assert!(!refused.needs_source(&done), "a download answers it");
            assert_eq!(coming_next(&[refused], &[], None)[0].action, CHOOSE);
            let mut sourceless = rule_of(3);
            sourceless.policy.preference = None;
            let rows = coming_next(&[sourceless], &[], Some(PauseReason::Charging));
            assert_eq!(
                (rows[0].detail.as_str(), rows[0].action),
                ("Needs a source", CHOOSE)
            );
            assert_eq!(rows.len(), 1, "asked once per show");
            let mut off = rule_of(1);
            off.policy.enabled = false;
            assert!(coming_next(&[off], &[], None).is_empty());
        });
    }
}
