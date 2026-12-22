//! Subtitle files next to a video: which video they belong to and what the
//! rest of their name says.

use crate::parse::contains_ci;

/// Larger files are not loaded (same limit as the player).
pub const MAX_BYTES: u64 = 8 << 20;

/// Format of a subtitle file name. `sub` is missing on purpose: it needs an
/// `idx` file and is not supported yet.
pub fn format(name: &str) -> Option<&'static str> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || name.starts_with('.') {
        return None;
    }
    ["srt", "ass", "ssa", "vtt"]
        .into_iter()
        .find(|format| ext.eq_ignore_ascii_case(format))
}

pub fn is_subs_dir(name: &str) -> bool {
    contains_ci(&["subs", "sub", "subtitles", "subtitle"], name)
}

/// What the words behind the video's name say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Label {
    pub language: Option<String>,
    pub forced: bool,
    pub sdh: bool,
    /// Every word was understood.
    pub clear: bool,
}

/// Reads ".hr", ".en.forced", "2_English", "pt-BR", "eng.sdh".
pub fn read_label(rest: &str) -> Label {
    let mut label = Label {
        clear: true,
        ..Label::default()
    };
    let words = rest
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty());
    for word in words {
        if contains_ci(&["forced", "foreign"], word) {
            label.forced = true;
        } else if contains_ci(&["sdh", "cc", "hi"], word)
            && (label.language.is_some() || word != "hi")
        {
            // "hi" is Hindi when it is the only language.
            label.sdh = true;
        } else if let Some(code) = language(word) {
            // "zh-Hans" and "pt-BR": the first word is the language.
            if label.language.is_none() {
                label.language = Some(code.to_owned());
            } else if !is_region(word) {
                label.clear = false;
            }
        } else if !(is_region(word)
            || contains_ci(&["default", "full", "sub", "subs"], word)
            || (word.len() <= 2 && word.bytes().all(|byte| byte.is_ascii_digit())))
        {
            label.clear = false;
        }
    }
    label
}

fn is_region(word: &str) -> bool {
    contains_ci(
        &[
            "br", "pt", "us", "gb", "uk", "hans", "hant", "cn", "tw", "hk", "la", "mx", "latn",
            "cyrl", "419",
        ],
        word,
    )
}

/// Two-letter code of a language code or name.
fn language(word: &str) -> Option<&'static str> {
    const LANGUAGES: &[&[&str]] = &[
        &["en", "eng", "english", "engleski"],
        &["hr", "hrv", "scr", "croatian", "hrvatski"],
        &["sr", "srp", "scc", "serbian", "srpski"],
        &["bs", "bos", "bosnian", "bosanski"],
        &["sl", "slv", "slovenian", "slovenski"],
        &["mk", "mkd", "mac", "macedonian"],
        &["de", "ger", "deu", "german", "deutsch"],
        &["fr", "fre", "fra", "french", "français", "francais"],
        &["es", "spa", "spanish", "español", "espanol"],
        &["it", "ita", "italian", "italiano"],
        &["pt", "por", "pob", "portuguese", "português"],
        &["nl", "dut", "nld", "dutch"],
        &["pl", "pol", "polish"],
        &["cs", "cze", "ces", "czech"],
        &["sk", "slo", "slk", "slovak"],
        &["hu", "hun", "hungarian"],
        &["ro", "rum", "ron", "romanian"],
        &["bg", "bul", "bulgarian"],
        &["sq", "alb", "sqi", "albanian"],
        &["el", "gre", "ell", "greek"],
        &["tr", "tur", "turkish"],
        &["ru", "rus", "russian"],
        &["uk", "ukr", "ukrainian"],
        &["sv", "swe", "swedish"],
        &["no", "nor", "nob", "nb", "norwegian"],
        &["da", "dan", "danish"],
        &["fi", "fin", "finnish"],
        &["is", "ice", "isl", "icelandic"],
        &["et", "est", "estonian"],
        &["lv", "lav", "latvian"],
        &["lt", "lit", "lithuanian"],
        &["ja", "jpn", "jp", "japanese"],
        &["zh", "chi", "zho", "chs", "cht", "chinese"],
        &["ko", "kor", "korean"],
        &["ar", "ara", "arabic"],
        &["he", "heb", "hebrew"],
        &["fa", "per", "fas", "persian"],
        &["hi", "hin", "hindi"],
        &["th", "tha", "thai"],
        &["vi", "vie", "vietnamese"],
        &["id", "ind", "indonesian"],
        &["ms", "may", "msa", "malay"],
        &["ca", "cat", "catalan"],
    ];
    LANGUAGES
        .iter()
        .find(|names| contains_ci(names, word))
        .map(|names| names[0])
}

/// The video a subtitle belongs to, and its label. `videos` and `subtitle` are
/// names without extension. `apart` is true for files in a "Subs" folder and
/// `only` when it is the only subtitle there is.
pub fn owner(videos: &[String], subtitle: &str, apart: bool, only: bool) -> Option<(usize, Label)> {
    let lower = subtitle.to_lowercase();
    // "Movie 2.srt" belongs to "Movie 2", not to "Movie": longest name wins.
    let found = videos
        .iter()
        .enumerate()
        .filter_map(|(at, video)| {
            let rest = lower.strip_prefix(&video.to_lowercase())?;
            let clean = rest.is_empty() || rest.starts_with(['.', '_', '-', ' ', '[', '(']);
            clean.then(|| (video.len(), at, read_label(rest)))
        })
        .max_by_key(|(length, ..)| *length);
    if let Some((_, at, label)) = found
        && label.clear
    {
        return Some((at, label));
    }
    // With one video in the folder there is nothing to confuse it with.
    (videos.len() == 1 && (apart || only)).then(|| {
        let mut label = read_label(&lower);
        label.clear = false;
        (0, label)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(videos: &[&str], subtitle: &str, apart: bool, only: bool) -> Option<(usize, String)> {
        let videos: Vec<String> = videos.iter().map(|name| (*name).to_owned()).collect();
        owner(&videos, subtitle, apart, only).map(|(at, label)| {
            let mut text = label.language.unwrap_or_default();
            text.push_str(if label.forced { " forced" } else { "" });
            text.push_str(if label.sdh { " sdh" } else { "" });
            (at, text)
        })
    }

    #[test]
    fn formats() {
        assert_eq!(format("a.SRT"), Some("srt"));
        assert_eq!(format("a.sub"), None);
        assert_eq!(format(".srt"), None);
        assert_eq!(format("srt"), None);
    }

    #[test]
    fn labels_behind_the_name() {
        for (name, expected) in [
            ("Dune (2021)", ""),
            ("dune (2021).hr", "hr"),
            ("Dune (2021).eng", "en"),
            ("Dune (2021).en.forced", "en forced"),
            ("Dune (2021).en.sdh", "en sdh"),
            ("Dune (2021).en.hi", "en sdh"),
            ("Dune (2021).hi", "hi"),
            ("Dune (2021).pt-BR", "pt"),
            ("Dune (2021).zh-Hans", "zh"),
            ("Dune (2021)_Croatian", "hr"),
            ("Dune (2021).forced", " forced"),
        ] {
            let found = find(&["Dune (2021)", "Other"], name, false, false);
            assert_eq!(found, Some((0, expected.to_owned())), "{name}");
        }
    }

    #[test]
    fn the_longest_name_wins_and_strangers_stay_out() {
        let videos = ["Movie", "Movie 2", "Show S01E1"];
        assert_eq!(
            find(&videos, "Movie 2.hr", false, false),
            Some((1, "hr".into()))
        );
        assert_eq!(
            find(&videos, "Movie.hr", false, false),
            Some((0, "hr".into()))
        );
        assert_eq!(find(&videos, "Show S01E10", false, false), None);
        assert_eq!(find(&videos, "Movie Reloaded", false, false), None);
        assert_eq!(find(&videos, "English", true, true), None);
    }

    #[test]
    fn one_video_takes_what_can_only_be_its_own() {
        assert_eq!(
            find(&["Movie"], "2_English", true, false),
            Some((0, "en".into()))
        );
        assert_eq!(
            find(&["Movie"], "random name", false, true),
            Some((0, "".into()))
        );
        assert_eq!(find(&["Movie"], "random name", false, false), None);
    }
}
