//! What Nova has seen of each episode's audio and subtitles, so the Detail
//! page and episode cards can say "Dub EN · to E8" at a glance.
//!
//! Two kinds of evidence, both local observations (a rebuildable cache, not
//! synced): the stream list of an episode (release words read by
//! `nova_config::release_audio`, plus structured addon languages) and the
//! real embedded tracks mpv reports once an episode plays. A dub means an
//! audio language other than the title's original one; without a known
//! original language only an explicit "Dub" marker counts, so a Western show
//! never gets a guessed dub.
use super::*;
use nova_config::release_audio::AudioKind;

const KEY_PREFIX: &str = "audio_seen:v1:";
/// Bounded per title; the oldest observations go first.
const MAX_EPISODES: usize = 600;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct EpisodeAudio {
    /// Some source of this episode has a dub (languages may be unknown).
    pub dub: bool,
    pub dub_languages: Vec<String>,
    /// Original audio plus a dub in one release, languages unknown.
    pub dual: bool,
    /// A subbed source (original audio) exists.
    pub sub: bool,
    pub subtitles: Vec<String>,
    /// Confirmed by the tracks of real playback.
    pub played: bool,
    /// Its stream list was read. Only these episodes can end a dub run
    /// ("to E8"): a playback-only record knows one file, not every source.
    pub listed: bool,
    pub seen_at: u64,
}

type TitleAudio = HashMap<String, EpisodeAudio>;

fn key(title_id: &str) -> String {
    format!("{KEY_PREFIX}{title_id}")
}

pub(super) fn title_audio(title_id: &str) -> TitleAudio {
    read_json(&key(title_id)).unwrap_or_default()
}

fn union(into: &mut Vec<String>, from: impl IntoIterator<Item = String>) {
    for language in from {
        if !into.contains(&language) {
            into.push(language);
        }
    }
}

/// Merge `fresh` into the stored episode and save when anything changed.
fn record(title_id: &str, episode_id: &str, fresh: EpisodeAudio) -> bool {
    if title_id.is_empty() || episode_id.is_empty() {
        return false;
    }
    let mut all = title_audio(title_id);
    let entry = all.entry(episode_id.to_owned()).or_default();
    let before = entry.clone();
    entry.dub |= fresh.dub;
    union(&mut entry.dub_languages, fresh.dub_languages);
    entry.dual |= fresh.dual;
    entry.sub |= fresh.sub;
    union(&mut entry.subtitles, fresh.subtitles);
    entry.played |= fresh.played;
    entry.listed |= fresh.listed;
    let changed = *entry != before;
    if !changed {
        return false;
    }
    entry.seen_at = nova_config::now_ms();
    if all.len() > MAX_EPISODES {
        let mut ages = all
            .iter()
            .map(|(id, e)| (e.seen_at, id.clone()))
            .collect::<Vec<_>>();
        ages.sort();
        for (_, id) in ages.iter().take(all.len() - MAX_EPISODES) {
            all.remove(id);
        }
    }
    write_json(&key(title_id), &all);
    true
}

/// Titles untouched this long lose their record: the next stream list
/// rebuilds it.
const KEEP_MS: u64 = 365 * 24 * 60 * 60 * 1000;

/// Drop titles whose newest observation is older than [`KEEP_MS`] (or that
/// no longer parse). Runs off the UI thread with the local cache cleanup.
pub(super) fn prune(now_ms: u64) {
    let Ok(rows) = storage::try_scan_prefix(KEY_PREFIX) else {
        return;
    };
    let stale = rows
        .into_iter()
        .filter(|(_, value)| {
            serde_json::from_str::<TitleAudio>(value).map_or(true, |all| {
                let newest = all.values().map(|e| e.seen_at).max().unwrap_or(0);
                newest.saturating_add(KEEP_MS) < now_ms
            })
        })
        .map(|(key, _)| (key, None))
        .collect::<Vec<_>>();
    if !stale.is_empty()
        && let Err(error) = storage::try_write_batch(&stale)
    {
        storage::report(error);
    }
}

/// The title's original spoken language: the addon's `language` field, else
/// Japan/Korea for anime-style metadata (country, or an anime catalog id).
pub(super) fn original_language(
    title_id: &str,
    details: &detail_extras::DetailExtras,
) -> Option<String> {
    if let Some(language) = details
        .language
        .split([',', '/'])
        .map(str::trim)
        .find_map(nova_config::stream_filters::audio_language)
    {
        return Some(language);
    }
    let country = details.country.to_ascii_lowercase();
    if country.contains("japan") || country.split([',', ' ']).any(|c| c == "jp") {
        return Some("ja".into());
    }
    if country.contains("korea") || country.split([',', ' ']).any(|c| c == "kr") {
        return Some("ko".into());
    }
    let prefix = title_id.split(':').next().unwrap_or_default();
    matches!(prefix, "kitsu" | "mal" | "anilist" | "anidb").then(|| "ja".into())
}

/// One stream row's audio, as its chip shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RowAudio {
    pub kind: AudioKind,
    /// Every audio language the row names (structured first, then words).
    pub languages: Vec<String>,
    /// The dubbed languages among them, when known.
    pub dub_languages: Vec<String>,
    pub subtitles: Vec<String>,
}

pub(super) fn row_audio(card: &streams::StreamCardText, original: Option<&str>) -> RowAudio {
    let structured = &card.filter_facts.audio_languages;
    let mut languages = structured.clone();
    union(&mut languages, card.release_audio.languages.iter().cloned());
    let base = |language: &String| language.split('-').next().unwrap_or(language).to_owned();
    let non_original = |languages: &[String]| -> Vec<String> {
        match original {
            Some(original) => languages
                .iter()
                .filter(|l| base(l) != original)
                .cloned()
                .collect(),
            None => Vec::new(),
        }
    };
    let (kind, dub_languages) = match card.release_audio.kind {
        AudioKind::Dub => {
            // "English Dub" names it; otherwise any non-original language.
            let named = non_original(&languages);
            let named = if named.is_empty() && original.is_none() {
                card.release_audio.languages.clone()
            } else {
                named
            };
            (AudioKind::Dub, named)
        }
        AudioKind::Dual => (AudioKind::Dual, non_original(&languages)),
        AudioKind::Sub => (AudioKind::Sub, Vec::new()),
        AudioKind::Unknown => {
            // Only structured audio can make a dub here: flags on their own
            // often list subtitle languages ("multi-sub" packs).
            let others = non_original(structured);
            let has_original = original.is_some_and(|o| structured.iter().any(|l| base(l) == o));
            if others.is_empty() {
                (AudioKind::Unknown, Vec::new())
            } else if has_original {
                (AudioKind::Dual, others)
            } else {
                (AudioKind::Dub, others)
            }
        }
    };
    RowAudio {
        kind,
        languages,
        dub_languages,
        subtitles: card.filter_facts.subtitle_languages.clone(),
    }
}

/// The stream row chip text: (audio, is a dub, subtitles).
pub(super) fn row_chips(audio: &RowAudio) -> (String, bool, String) {
    let label = match audio.kind {
        AudioKind::Dub => text::audio_chip(3, &audio.dub_languages),
        AudioKind::Dual => text::audio_chip(2, &audio.languages),
        AudioKind::Sub => text::audio_chip(1, &[]),
        AudioKind::Unknown => text::audio_chip(0, &audio.languages),
    };
    let dub = matches!(audio.kind, AudioKind::Dub | AudioKind::Dual);
    (label, dub, text::subs_chip(&audio.subtitles))
}

/// Episode cards: a short tag only when the episode is known to have a dub.
pub(super) fn episode_tag(episode: Option<&EpisodeAudio>) -> String {
    match episode {
        Some(e) if e.dub => text::audio_chip(3, &e.dub_languages),
        Some(e) if e.dual => text::audio_chip(2, &[]),
        _ => String::new(),
    }
}

/// The Detail page's chips for a whole title, plus whether the first is a
/// dub (drawn in the accent). `videos` orders episodes for "to E8".
pub(super) fn title_chips(all: &TitleAudio, videos: &[Video]) -> Vec<(String, bool)> {
    if all.is_empty() {
        return Vec::new();
    }
    let mut chips = Vec::new();
    let mut dub_languages = Vec::new();
    let mut subtitles = Vec::new();
    let (mut dub, mut dual, mut sub) = (false, false, false);
    for episode in all.values() {
        dub |= episode.dub;
        dual |= episode.dual;
        sub |= episode.sub;
        if episode.dub {
            union(&mut dub_languages, episode.dub_languages.iter().cloned());
        }
        union(&mut subtitles, episode.subtitles.iter().cloned());
    }
    if sub {
        chips.push((text::audio_chip(1, &[]), false));
    }
    if dub {
        // The newest episode with any evidence: when it has no dub but an
        // earlier one does, the dub trails the release ("to E8").
        let ordered = videos
            .iter()
            .filter(|v| all.get(&v.id).is_some_and(|e| e.listed || e.dub))
            .collect::<Vec<_>>();
        let last_seen = ordered.last();
        let last_dub = ordered
            .iter()
            .rev()
            .find(|v| all.get(&v.id).is_some_and(|e| e.dub));
        let through = match (last_seen, last_dub) {
            (Some(seen), Some(dubbed)) if seen.id != dubbed.id => {
                Some(episode_short(dubbed, videos))
            }
            _ => None,
        };
        chips.push((
            text::title_dub_chip(&dub_languages, through.as_deref()),
            true,
        ));
    } else if dual {
        chips.push((text::audio_chip(2, &[]), true));
    }
    let subs = text::subs_chip(&subtitles);
    if !subs.is_empty() {
        chips.push((subs, false));
    }
    chips
}

fn episode_short(video: &Video, videos: &[Video]) -> String {
    let seasons = videos
        .iter()
        .filter_map(|v| v.season)
        .filter(|s| *s > 0)
        .collect::<HashSet<_>>();
    match (video.season, video.episode) {
        (Some(season), Some(episode)) if seasons.len() > 1 => format!("S{season} E{episode}"),
        (_, Some(episode)) => format!("E{episode}"),
        _ => video.label().to_string(),
    }
}

impl Bridge {
    /// The open title's original language (Detail metadata).
    pub(super) fn modal_original_language(&self) -> Option<String> {
        let state = self.shared.lock().unwrap();
        let modal = state.modal_item.as_ref()?;
        original_language(&modal.id, &modal.details)
    }

    /// Every add-on answered for the open episode: remember what its stream
    /// list says about dubs and subtitles.
    pub(super) fn record_stream_audio(&self) {
        let (title_id, episode_id, original, rows) = {
            let state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            let rows = state
                .stream_all
                .iter()
                .filter(|row| row.download.is_none())
                .map(|row| row.card.clone())
                .collect::<Vec<_>>();
            (
                modal.id.clone(),
                modal.request_id.clone(),
                original_language(&modal.id, &modal.details),
                rows,
            )
        };
        if rows.is_empty() {
            return;
        }
        let mut fresh = EpisodeAudio {
            listed: true,
            ..Default::default()
        };
        for card in &rows {
            let audio = row_audio(card, original.as_deref());
            match audio.kind {
                AudioKind::Dub => {
                    fresh.dub = true;
                    union(&mut fresh.dub_languages, audio.dub_languages);
                }
                AudioKind::Dual => {
                    if audio.dub_languages.is_empty() {
                        fresh.dual = true;
                    } else {
                        fresh.dub = true;
                        union(&mut fresh.dub_languages, audio.dub_languages);
                    }
                }
                AudioKind::Sub => fresh.sub = true,
                AudioKind::Unknown => {}
            }
            union(&mut fresh.subtitles, audio.subtitles);
        }
        if record(&title_id, &episode_id, fresh) {
            self.refresh_title_audio_ui();
        }
    }

    /// The playing episode's real embedded tracks, once per opening.
    pub(super) fn record_played_audio(&self) {
        let (title_id, episode_id, session) = {
            let state = self.shared.lock().unwrap();
            let Some(target) = state.playback.as_ref() else {
                return;
            };
            if state.audio_seen_session == target.session {
                return;
            }
            (
                target.series_id.clone(),
                target.episode_id.clone(),
                target.session,
            )
        };
        // `None` until mpv lists the tracks; once it has, read them once
        // even when no audio track is tagged, so later ticks skip all this.
        let Some((audio, subtitles)) = self.player.embedded_track_languages() else {
            return;
        };
        self.shared.lock().unwrap().audio_seen_session = session;
        if audio.is_empty() {
            return;
        }
        let details = {
            let state = self.shared.lock().unwrap();
            state
                .modal_item
                .as_ref()
                .filter(|m| m.id == title_id)
                .map(|m| m.details.clone())
        };
        let original = details
            .as_ref()
            .and_then(|d| original_language(&title_id, d))
            .or_else(|| original_language(&title_id, &Default::default()));
        let mut fresh = EpisodeAudio {
            played: true,
            subtitles,
            ..Default::default()
        };
        if let Some(original) = original.as_deref() {
            let others = audio
                .iter()
                .filter(|l| l.split('-').next() != Some(original))
                .cloned()
                .collect::<Vec<_>>();
            if !others.is_empty() {
                fresh.dub = true;
                fresh.dub_languages = others;
            }
            // Original audio alone is no "Sub": a Western show played in its
            // own language would gain one (as `row_audio` reads it too).
        }
        if record(&title_id, &episode_id, fresh) {
            self.refresh_title_audio_ui();
        }
    }

    /// Publish the open title's chips and refresh the episode tags.
    pub(super) fn refresh_title_audio_ui(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let (title_id, videos) = {
            let state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            (modal.id.clone(), modal.videos.clone())
        };
        let all = title_audio(&title_id);
        let chips = title_chips(&all, &videos)
            .into_iter()
            .map(|(label, accent)| crate::AudioChip {
                label: label.into(),
                accent,
            })
            .collect::<Vec<_>>();
        let mut details = app.get_selected_details();
        details.audio = Rc::new(VecModel::from(chips)).into();
        app.set_selected_details(details);
        let rows = app.get_episode_rows();
        for index in 0..rows.row_count() {
            let Some(mut row) = rows.row_data(index) else {
                continue;
            };
            let tag = episode_tag(all.get(row.id.as_str()));
            if row.audio_tag.as_str() != tag {
                row.audio_tag = tag.into();
                rows.set_row_data(index, row);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(text: &str, audio: &[&str], subs: &[&str]) -> streams::StreamCardText {
        streams::StreamCardText {
            release_audio: nova_config::release_audio::release_audio(text),
            filter_facts: nova_config::stream_filters::StreamFacts {
                audio_languages: audio.iter().map(|s| s.to_string()).collect(),
                subtitle_languages: subs.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn rows_classify_against_the_original_language() {
        let ja = Some("ja");
        let a = row_audio(&card("AniKoto · A-Dub", &[], &[]), ja);
        assert_eq!((a.kind, a.dub_languages), (AudioKind::Dub, vec![]));
        let a = row_audio(&card("Show [Dual Audio]", &["ja", "en"], &["en"]), ja);
        assert_eq!(
            (a.kind, a.dub_languages),
            (AudioKind::Dual, vec!["en".to_string()])
        );
        // Structured English audio on an anime with no Japanese: a dub.
        let a = row_audio(&card("Show 1080p", &["en"], &[]), ja);
        assert_eq!(
            (a.kind, a.dub_languages),
            (AudioKind::Dub, vec!["en".to_string()])
        );
        // A Western show in its own language says nothing about dubs.
        let a = row_audio(&card("Show 1080p", &["en"], &[]), Some("en"));
        assert_eq!(a.kind, AudioKind::Unknown);
        // Flags alone never make a dub, even with a known original: they
        // often list subtitle languages.
        let a = row_audio(&card("Show 1080p 🇬🇧 🇵🇹 🇪🇸", &[], &[]), ja);
        assert_eq!(a.kind, AudioKind::Unknown);
        // Without an original language only explicit words count.
        let a = row_audio(&card("Show 1080p 🇬🇧 🇮🇹", &[], &[]), None);
        assert_eq!(a.kind, AudioKind::Unknown);
        let a = row_audio(&card("Show English Dub", &[], &[]), None);
        assert_eq!(
            (a.kind, a.dub_languages),
            (AudioKind::Dub, vec!["en".to_string()])
        );
    }

    #[test]
    fn original_language_from_metadata_or_anime_ids() {
        let details = |language: &str, country: &str| detail_extras::DetailExtras {
            language: language.into(),
            country: country.into(),
            ..Default::default()
        };
        assert_eq!(
            original_language("tt1", &details("English", "US")).as_deref(),
            Some("en")
        );
        assert_eq!(
            original_language("tt1", &details("", "Japan")).as_deref(),
            Some("ja")
        );
        assert_eq!(
            original_language("kitsu:1", &details("", "")).as_deref(),
            Some("ja")
        );
        assert_eq!(original_language("tt1", &details("", "")), None);
    }

    #[test]
    fn title_chips_show_a_trailing_dub() {
        let video = |n: u32| Video {
            id: format!("s:1:{n}"),
            season: Some(1),
            episode: Some(n),
            ..Default::default()
        };
        let videos = (1..=10).map(video).collect::<Vec<_>>();
        let mut all = TitleAudio::new();
        for n in 1..=8 {
            all.insert(
                format!("s:1:{n}"),
                EpisodeAudio {
                    dub: true,
                    dub_languages: vec!["en".into()],
                    sub: true,
                    subtitles: vec!["en".into(), "hr".into()],
                    listed: true,
                    ..Default::default()
                },
            );
        }
        all.insert(
            "s:1:9".into(),
            EpisodeAudio {
                sub: true,
                listed: true,
                ..Default::default()
            },
        );
        // Played without its stream list: says nothing about E10's sources.
        all.insert(
            "s:1:10".into(),
            EpisodeAudio {
                played: true,
                ..Default::default()
            },
        );
        let chips = title_chips(&all, &videos);
        let labels = chips.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>();
        assert_eq!(labels, ["Sub", "Dub EN · to E8", "Subs EN · HR"]);
        assert_eq!(chips[1].1, true);
        all.get_mut("s:1:9").unwrap().dub = true;
        let chips = title_chips(&all, &videos);
        assert_eq!(chips[1].0, "Dub EN");
    }
}
