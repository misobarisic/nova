//! What a release says about its audio in words: "English Dub", "Dual
//! audio", "H-Sub", "[dub]", flag emoji. `stream_filters::advertised` never
//! ranks or filters on these (bare words in titles are too loose for a rule
//! that hides streams); this reading only labels stream rows and the
//! per-episode summaries the Detail page shows, so a wrong guess costs a chip,
//! never a stream.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioKind {
    #[default]
    Unknown,
    /// Original audio with subtitles ("H-Sub", "[sub]", "VOSTFR").
    Sub,
    /// Original plus at least one dub ("Dual audio", "Multi-Audio").
    Dual,
    /// A dubbed track, maybe in a named language ("English Dub", "A-Dub").
    Dub,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseAudio {
    pub kind: AudioKind,
    /// Audio languages the release names: the word before "Dub" and flag
    /// emoji. Never exhaustive.
    pub languages: Vec<String>,
}

/// Words that mark a dubbed track, in the languages release names use.
const DUB_WORDS: &[&str] = &[
    "dub", "dubs", "dubbed", "dubbing", "dublado", "dublagem", "doblado", "doblaje", "dubbato",
    "doppiato",
];
/// Words that mark original audio with subtitles. "Multi-Subs" and "ESub"
/// only describe subtitle tracks, so they are not in this list.
const SUB_WORDS: &[&str] = &[
    "sub", "subbed", "hsub", "hardsub", "softsub", "vostfr", "vost",
];

/// A short language word before "Dub" ("Eng Dub", "ITA-Dub"). Only these:
/// ISO 639-3 also names rare languages with everyday words ("dual", "raw").
fn dub_language(token: &str) -> Option<String> {
    const SHORT: &[&str] = &[
        "en", "eng", "it", "ita", "de", "ger", "deu", "fr", "fre", "fra", "es", "spa", "esp", "pt",
        "por", "ru", "rus", "hi", "hin", "ja", "jp", "jap", "jpn", "ko", "kor", "zh", "chi", "zho",
        "ta", "tam", "te", "tel", "ar", "ara", "tr", "tur", "pl", "pol", "ukr", "hu", "hun", "cs",
        "cze", "hr", "hrv", "lat",
    ];
    let lower = token.to_ascii_lowercase();
    if lower == "lat" {
        // Latin American Spanish ("LAT Dub"), not Latin.
        return Some("es".into());
    }
    if lower.len() <= 3 {
        return SHORT
            .contains(&lower.as_str())
            .then(|| crate::playback_preferences::normalize_language(&lower))
            .flatten();
    }
    let language = crate::stream_filters::audio_language(&lower)?;
    // Full names only ("English"), never a long code that happens to match.
    (language.len() == 2).then_some(language)
}

/// The language of a regional-indicator flag ("🇬🇧" → `en`). Only countries
/// whose flag on a release nearly always means that audio language.
fn flag_language(a: char, b: char) -> Option<&'static str> {
    let letter = |c: char| char::from_u32(c as u32 - 0x1F1E6 + u32::from(b'A'));
    let code = [letter(a)?, letter(b)?].iter().collect::<String>();
    Some(match code.as_str() {
        "GB" | "US" | "AU" | "CA" | "NZ" | "IE" => "en",
        "IT" => "it",
        "JP" => "ja",
        "DE" | "AT" => "de",
        "FR" => "fr",
        "ES" | "MX" | "AR" | "CO" | "CL" => "es",
        "PT" | "BR" => "pt",
        "RU" => "ru",
        "IN" => "hi",
        "KR" => "ko",
        "CN" | "TW" | "HK" => "zh",
        "PL" => "pl",
        "HR" => "hr",
        "RS" => "sr",
        "TR" => "tr",
        "NL" => "nl",
        "SE" => "sv",
        "UA" => "uk",
        "HU" => "hu",
        "CZ" => "cs",
        "GR" => "el",
        "RO" => "ro",
        "TH" => "th",
        "VN" => "vi",
        "ID" => "id",
        _ => return None,
    })
}

pub fn release_audio(text: &str) -> ReleaseAudio {
    let text = text.chars().take(8192).collect::<String>();
    let mut languages = Vec::<String>::new();
    let push = |languages: &mut Vec<String>, language: String| {
        if !languages.contains(&language) {
            languages.push(language);
        }
    };
    let chars = text.chars().collect::<Vec<_>>();
    let indicator = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
    let mut index = 0;
    while index + 1 < chars.len() {
        if indicator(chars[index]) && indicator(chars[index + 1]) {
            if let Some(language) = flag_language(chars[index], chars[index + 1]) {
                push(&mut languages, language.to_owned());
            }
            index += 2;
        } else {
            index += 1;
        }
    }

    let lower = text.to_lowercase();
    let tokens = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let mut dub = false;
    let mut dual = false;
    let mut sub = false;
    for (i, token) in tokens.iter().enumerate() {
        let previous = i.checked_sub(1).map(|p| tokens[p]);
        let next = tokens.get(i + 1).copied();
        if DUB_WORDS.contains(token) {
            dub = true;
            if let Some(language) = previous.and_then(dub_language) {
                push(&mut languages, language);
            }
            continue;
        }
        // Glued forms: "EngDub", "ITAdub".
        if let Some(prefix) = token.strip_suffix("dub").filter(|p| p.len() >= 2)
            && let Some(language) = dub_language(prefix)
        {
            dub = true;
            push(&mut languages, language);
            continue;
        }
        if (matches!(*token, "dual" | "multi") && matches!(next, Some("audio" | "audios")))
            || matches!(*token, "dualaudio" | "multiaudio")
        {
            dual = true;
            continue;
        }
        // "Multi-Sub" lists subtitle tracks; "No Sub" denies one; "Sub-Zero"
        // is a name.
        if SUB_WORDS.contains(token)
            && !matches!(previous, Some("multi" | "no"))
            && next != Some("zero")
        {
            sub = true;
        }
    }
    let kind = if dub {
        AudioKind::Dub
    } else if dual {
        AudioKind::Dual
    } else if sub {
        AudioKind::Sub
    } else {
        AudioKind::Unknown
    };
    ReleaseAudio { kind, languages }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> (AudioKind, Vec<&'static str>) {
        let audio = release_audio(text);
        let languages = audio
            .languages
            .iter()
            .map(|l| &*Box::leak(l.clone().into_boxed_str()))
            .collect();
        (audio.kind, languages)
    }

    #[test]
    fn anime_addon_labels_become_sub_or_dub() {
        assert_eq!(read("AniKoto HD-1 · H-Sub"), (AudioKind::Sub, vec![]));
        assert_eq!(read("AniKoto HD-1 · A-Dub"), (AudioKind::Dub, vec![]));
        assert_eq!(read("Re:ANIME Vidstream [dub]"), (AudioKind::Dub, vec![]));
        assert_eq!(read("Re:ANIME Vidstream [sub]"), (AudioKind::Sub, vec![]));
    }

    #[test]
    fn named_dub_languages_and_glued_forms() {
        assert_eq!(
            read("[Sour] Steins;Gate 0 - 01 English Dub 1080p"),
            (AudioKind::Dub, vec!["en"])
        );
        assert_eq!(
            read("Show S01E01 ITA-Dub 720p"),
            (AudioKind::Dub, vec!["it"])
        );
        assert_eq!(read("Show.EngDub.1080p"), (AudioKind::Dub, vec!["en"]));
        assert_eq!(read("Show LAT Dub"), (AudioKind::Dub, vec!["es"]));
        // "UK" is the country, not Ukrainian.
        assert_eq!(read("Show UK Dub"), (AudioKind::Dub, vec![]));
        assert_eq!(read("Show Japanese Dubbed"), (AudioKind::Dub, vec!["ja"]));
    }

    #[test]
    fn dual_and_multi_audio_but_not_multi_subs() {
        assert_eq!(
            read("[Group] Show - 01 (1080p) [Dual Audio]"),
            (AudioKind::Dual, vec![])
        );
        assert_eq!(
            read("Show.S01.Multi-Audio.1080p"),
            (AudioKind::Dual, vec![])
        );
        assert_eq!(
            read("Show.S01.1080p.Multi-Subs"),
            (AudioKind::Unknown, vec![])
        );
        assert_eq!(read("Show 2024 1080p ESub"), (AudioKind::Unknown, vec![]));
        assert_eq!(read("Show MULTi 1080p"), (AudioKind::Unknown, vec![]));
    }

    #[test]
    fn flags_name_languages_without_claiming_a_dub() {
        assert_eq!(
            read("Show 1080p\n🇬🇧 / 🇮🇹"),
            (AudioKind::Unknown, vec!["en", "it"])
        );
        assert_eq!(
            read("Show [Dual Audio] 🇯🇵 🇺🇸"),
            (AudioKind::Dual, vec!["ja", "en"])
        );
    }

    #[test]
    fn ordinary_titles_stay_unknown() {
        for text in [
            "An English Movie 2023 1080p WEB-DL",
            "Submarine 2010 720p",
            "The Dubliners 1987",
            "Raw 2016 1080p",
            "Mortal Kombat Sub-Zero 1080p",
            "Show 1080p No Sub",
        ] {
            assert_eq!(read(text), (AudioKind::Unknown, vec![]), "{text}");
        }
    }
}
