//! The audio and subtitle labels of one stream row in the source picker
//! ("Dub EN", "Dual audio · JA · EN", "Subs EN · HR"), read from release
//! words (`nova_config::release_audio`) and structured addon languages. A dub
//! means an audio language other than the title's original one; without a
//! known original language only an explicit "Dub" marker counts, so a Western
//! show never gets a guessed dub.
use super::*;
use nova_config::release_audio::AudioKind;

/// Versions up to 0.0.89 also remembered each episode's dubs under this KV
/// prefix, for chips that Detail no longer shows.
const OLD_RECORDS: &str = "audio_seen:v1:";

/// Drop those leftover records. Runs off the UI thread with the local cache
/// cleanup; finds nothing after the first run.
pub(super) fn drop_old_records() {
    let Ok(rows) = storage::try_scan_prefix(OLD_RECORDS) else {
        return;
    };
    let old = rows
        .into_iter()
        .map(|(key, _)| (key, None))
        .collect::<Vec<_>>();
    if !old.is_empty()
        && let Err(error) = storage::try_write_batch(&old)
    {
        storage::report(error);
    }
}

fn union(into: &mut Vec<String>, from: impl IntoIterator<Item = String>) {
    for language in from {
        if !into.contains(&language) {
            into.push(language);
        }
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

impl Bridge {
    /// The open title's original language (Detail metadata).
    pub(super) fn modal_original_language(&self) -> Option<String> {
        let state = self.shared.lock().unwrap();
        let modal = state.modal_item.as_ref()?;
        original_language(&modal.id, &modal.details)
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
}
