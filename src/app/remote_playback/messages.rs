//! Device rows and the words shown about a remote session.
use super::*;

/// Addon labels are untrusted presentation data and sometimes fall back to the
/// source URL. Keep only display text, with a byte budget for the wire frame.
pub(super) fn remote_display_text(value: &str, max_bytes: usize) -> String {
    let mut output = String::new();
    for line in value.lines() {
        let lower = line.to_ascii_lowercase();
        if [
            "authorization",
            "bearer ",
            "token=",
            "api_key",
            "apikey",
            "password=",
            "secret=",
        ]
        .iter()
        .any(|key| lower.contains(key))
        {
            continue;
        }
        let words = line
            .split_whitespace()
            .filter(|word| {
                let word =
                    word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '"' | '\''));
                !word.contains("://")
                    && !word.to_ascii_lowercase().starts_with("magnet:")
                    && !word.starts_with('/')
                    && !word.starts_with('\\')
                    && !word.contains(":\\")
                    && !word.starts_with("./")
                    && !word.starts_with("../")
            })
            .collect::<Vec<_>>()
            .join(" ");
        if words.is_empty() {
            continue;
        }
        if !output.is_empty() && output.len() < max_bytes {
            output.push('\n');
        }
        for character in words.chars() {
            if output.len() + character.len_utf8() > max_bytes {
                return output;
            }
            output.push(character);
        }
    }
    output
}

pub(super) fn device_row(
    name: Option<String>,
    poll: Option<&PeerPoll>,
    peer: String,
) -> crate::RemoteDeviceRow {
    let snapshot = poll.and_then(|poll| poll.snapshot.as_ref());
    let ready = snapshot.is_some_and(|s| s.ready);
    // Another device answered first: this one is not known to be offline yet.
    let waiting = poll.is_none_or(|poll| poll.snapshot.is_none() && poll.failures == 0);
    crate::RemoteDeviceRow {
        name: name.unwrap_or_else(|| peer.clone()).into(),
        id: peer.into(),
        ready,
        has_session: snapshot.is_some_and(|s| s.ready && s.session.is_some()),
        playing_title: snapshot
            .filter(|s| s.session.is_some())
            .map(|s| s.title.clone())
            .unwrap_or_default()
            .into(),
        status: text::tr(if ready {
            "Available"
        } else if waiting {
            "Connecting…"
        } else {
            "Open Nova to connect"
        })
        .into(),
    }
}

pub(super) fn session_text(session: Option<SessionId>) -> String {
    session
        .map(|s| format!("{}:{}", s.epoch, s.sequence))
        .unwrap_or_default()
}

pub(super) fn error_text(error: &PlaybackError) -> String {
    // Do not display provider errors which could include source URLs or secrets.
    text::tr(match error {
        PlaybackError::Failed(code) if code == "profile_locked" => "Unlock on TV.",
        PlaybackError::Unavailable => "Open Nova on the playing device to connect.",
        PlaybackError::Unauthorized => "This device is no longer paired.",
        PlaybackError::StaleSession => "Playback changed. Refresh the controls and try again.",
        PlaybackError::Busy => "Leave remote control before starting playback on this device.",
        PlaybackError::NotFound => "This selection expired. Reload streams.",
        PlaybackError::Unsupported => "This control is unavailable on the playing device.",
        _ => "Could not contact the playing device. Try again.",
    })
    .to_string()
}

pub(super) fn remote_phase_text(snapshot: &PlaybackSnapshot) -> &'static str {
    text::tr(if snapshot.screenshot_busy {
        "Capturing screenshot…"
    } else if snapshot.screenshot_saved {
        "Screenshot saved on the playing device"
    } else if snapshot.screenshot_failed {
        "Screenshot failed on the playing device"
    } else {
        match snapshot.phase {
            PlaybackPhase::Loading => "Loading stream…",
            PlaybackPhase::Playing => "Playing",
            PlaybackPhase::Paused => "Paused",
            PlaybackPhase::Failed => "Playback failed",
            _ => "No active playback",
        }
    })
}

/// Receiver display hint carried inside an otherwise opaque offer ID. The
/// playback wire schema has no field for it, and older peers treat the ID as
/// opaque, so the suffix stays compatible in both directions. It only labels
/// a row; the receiver still validates the whole ID when starting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OfferHint {
    None,
    LastUsed,
    Recommended,
}

impl OfferHint {
    pub(super) fn suffix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::LastUsed => ":last",
            Self::Recommended => ":rec",
        }
    }
}

pub(super) fn offer_hint(id: &str) -> OfferHint {
    if id.ends_with(OfferHint::LastUsed.suffix()) {
        OfferHint::LastUsed
    } else if id.ends_with(OfferHint::Recommended.suffix()) {
        OfferHint::Recommended
    } else {
        OfferHint::None
    }
}

pub(super) fn remote_prompt_text(snapshot: &PlaybackSnapshot) -> &'static str {
    text::tr(if snapshot.resume_prompt {
        "Resume playback?"
    } else if snapshot.next_episode_prompt {
        "Choose streams for the next episode?"
    } else {
        ""
    })
}
