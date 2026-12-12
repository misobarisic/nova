//! People-facing track names for the Audio and Subtitles menus: "English"
//! over "5.1 · Dolby Digital Plus" rather than "eng — English 5.1" over
//! "eac3". Pure, so the wording is unit-tested without mpv.

use nova_config::playback_preferences::language_name;

/// What mpv's `track-list` says about one track.
#[derive(Default)]
pub(crate) struct TrackFacts<'a> {
    pub audio: bool,
    pub lang: &'a str,
    pub title: &'a str,
    pub codec: &'a str,
    pub channels: Option<i64>,
    pub hearing_impaired: bool,
    pub forced: bool,
}

/// `lang` is the language name, `title` the track's own name when it says
/// more than the language, and `detail` the menu's second line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TrackText {
    pub lang: String,
    pub title: String,
    pub detail: String,
}

fn tr(text: &str) -> String {
    nova_ui::backend_text::tr(text).to_string()
}

fn channels(count: i64) -> String {
    match count {
        1 => tr("Mono"),
        2 => tr("Stereo"),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        n if n > 0 => format!("{n} ch"),
        _ => String::new(),
    }
}

fn audio_codec(codec: &str) -> String {
    let codec = codec.to_ascii_lowercase();
    match codec.as_str() {
        "" => String::new(),
        "eac3" => "Dolby Digital Plus".to_owned(),
        "ac3" => "Dolby Digital".to_owned(),
        "truehd" | "mlp" => "Dolby TrueHD".to_owned(),
        "dts" | "dca" => "DTS".to_owned(),
        "aac" | "aac_latm" => "AAC".to_owned(),
        "opus" => "Opus".to_owned(),
        "vorbis" => "Vorbis".to_owned(),
        "flac" => "FLAC".to_owned(),
        "alac" => "ALAC".to_owned(),
        "mp3" | "mp2" => codec.to_ascii_uppercase(),
        c if c.starts_with("pcm") => "PCM".to_owned(),
        c => c.to_ascii_uppercase(),
    }
}

fn subtitle_kind(codec: &str) -> String {
    match codec.to_ascii_lowercase().as_str() {
        "ass" | "ssa" => tr("styled"),
        "hdmv_pgs_subtitle" | "pgs" | "dvd_subtitle" | "dvdsub" | "dvb_subtitle" | "vobsub" => {
            tr("image")
        }
        // Plain text formats (SubRip, WebVTT, mov_text) say nothing useful.
        _ => String::new(),
    }
}

/// How far Nova's subtitle appearance reaches a track: 0 plain text (fully),
/// 1 styled ASS/SSA (only with embedded styles overridden), 2 image-based
/// (timing only).
pub(crate) fn subtitle_format(codec: &str) -> i32 {
    match codec.to_ascii_lowercase().as_str() {
        "ass" | "ssa" => 1,
        "hdmv_pgs_subtitle" | "pgs" | "dvd_subtitle" | "dvdsub" | "dvb_subtitle" | "vobsub" => 2,
        _ => 0,
    }
}

pub(crate) fn track_text(facts: &TrackFacts) -> TrackText {
    let raw_title = facts.title.trim();
    let lang = language_name(facts.lang).unwrap_or_else(|| facts.lang.trim().to_owned());
    let lower_title = raw_title.to_lowercase();
    let lower_lang = lang.to_lowercase();
    // A title that only repeats the language ("English", "eng") adds nothing.
    let title = if raw_title.is_empty()
        || lower_title == lower_lang
        || lower_title == facts.lang.trim().to_lowercase()
    {
        String::new()
    } else {
        raw_title.to_owned()
    };
    let mut parts: Vec<String> = Vec::new();
    // Named tracks ("Commentary") still say their language unless the name
    // already does ("English 5.1").
    if !title.is_empty() && !lang.is_empty() && !lower_title.contains(&lower_lang) {
        parts.push(lang.clone());
    }
    if facts.audio {
        if let Some(count) = facts.channels {
            let text = channels(count);
            if !text.is_empty() && !lower_title.contains(&text.to_lowercase()) {
                parts.push(text);
            }
        }
        parts.push(audio_codec(facts.codec));
    } else {
        if facts.hearing_impaired {
            parts.push(tr("Hearing impaired"));
        }
        if facts.forced {
            parts.push(tr("Forced"));
        }
        parts.push(subtitle_kind(facts.codec));
    }
    parts.retain(|part| !part.is_empty());
    TrackText {
        lang,
        title,
        detail: parts.join(" · "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lang: &str, title: &str, detail: &str) -> TrackText {
        TrackText {
            lang: lang.into(),
            title: title.into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn audio_tracks_read_as_language_channels_and_format() {
        let facts = TrackFacts {
            audio: true,
            lang: "eng",
            codec: "eac3",
            channels: Some(6),
            ..Default::default()
        };
        assert_eq!(
            track_text(&facts),
            text("English", "", "5.1 · Dolby Digital Plus")
        );
        let commentary = TrackFacts {
            audio: true,
            lang: "eng",
            title: "Commentary",
            codec: "aac",
            channels: Some(2),
            ..Default::default()
        };
        assert_eq!(
            track_text(&commentary),
            text("English", "Commentary", "English · Stereo · AAC")
        );
        // The title already names the language and layout.
        let named = TrackFacts {
            audio: true,
            lang: "eng",
            title: "English 5.1",
            codec: "eac3",
            channels: Some(6),
            ..Default::default()
        };
        assert_eq!(
            track_text(&named),
            text("English", "English 5.1", "Dolby Digital Plus")
        );
    }

    #[test]
    fn subtitle_tracks_drop_plain_formats_and_keep_useful_flags() {
        let plain = TrackFacts {
            lang: "fre",
            title: "French",
            codec: "subrip",
            ..Default::default()
        };
        assert_eq!(track_text(&plain), text("French", "", ""));
        let sdh = TrackFacts {
            lang: "en",
            codec: "ass",
            hearing_impaired: true,
            ..Default::default()
        };
        assert_eq!(
            track_text(&sdh),
            text("English", "", "Hearing impaired · styled")
        );
        let unknown = TrackFacts {
            lang: "",
            title: "Signs",
            codec: "hdmv_pgs_subtitle",
            ..Default::default()
        };
        assert_eq!(track_text(&unknown), text("", "Signs", "image"));
        assert_eq!(subtitle_format("ass"), 1);
        assert_eq!(subtitle_format("hdmv_pgs_subtitle"), 2);
        assert_eq!(subtitle_format("subrip"), 0);
    }
}
