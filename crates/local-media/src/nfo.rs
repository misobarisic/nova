//! Ids from the `.nfo` files of Kodi, Jellyfin and Emby.
//!
//! Looked up as plain text: no XML parser, no entities, nothing is fetched.

use crate::{
    parse::{imdb_at, number},
    types::Ids,
};

/// More is never read from the file.
pub const MAX_BYTES: usize = 64 * 1024;

/// Ids of the title the file describes. Tags win over links.
pub fn read_ids(data: &[u8]) -> Ids {
    let cut = data.len() >= MAX_BYTES;
    let text = without_actors(&decode(&data[..data.len().min(MAX_BYTES)]));
    let mut ids = Ids::default();
    // <uniqueid type="imdb" default="true">tt0386676</uniqueid>
    for tag in tags(&text, "<uniqueid") {
        let Some(end) = text[tag..].find('>').map(|end| tag + end + 1) else {
            break;
        };
        let head = &text[tag..end];
        for space in ["imdb", "tmdb", "tvdb"] {
            if head.contains(&format!("\"{space}\"")) || head.contains(&format!("'{space}'")) {
                take(&mut ids, space, &text, end, cut);
            }
        }
    }
    for (tag, space) in [
        ("<imdbid>", "imdb"),
        ("<imdb_id>", "imdb"),
        ("<tmdbid>", "tmdb"),
        ("<tvdbid>", "tvdb"),
        // Old Kodi files: only the `tt` form says which space it is.
        ("<id>", "imdb"),
        ("imdb.com/title/", "imdb"),
        ("themoviedb.org/movie/", "tmdb"),
        ("themoviedb.org/tv/", "tmdb"),
    ] {
        for at in tags(&text, tag) {
            take(&mut ids, space, &text, at + tag.len(), cut);
        }
    }
    ids
}

fn tags<'a>(text: &'a str, tag: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(tag).map(|(at, _)| at)
}

/// Keeps the first id of each space.
fn take(ids: &mut Ids, space: &str, text: &str, at: usize, cut: bool) {
    let bytes = text.as_bytes();
    let at = at + (text[at..].len() - text[at..].trim_start().len());
    // A number at the end of a cut file may miss its last digits.
    let whole = |end: usize| !cut || end < bytes.len();
    if space == "imdb" {
        if let Some((id, end)) = imdb_at(bytes, at)
            && whole(end)
        {
            ids.imdb.get_or_insert(id);
        }
    } else if let Some((value, end)) = number(bytes, at, 1, 9)
        && value > 0
        && whole(end)
    {
        let slot = if space == "tmdb" {
            &mut ids.tmdb
        } else {
            &mut ids.tvdb
        };
        slot.get_or_insert(value);
    }
}

/// Emby writes the ids of persons with the same tags.
fn without_actors(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<actor>") {
        result.push_str(&rest[..start]);
        match rest[start..].find("</actor>") {
            Some(end) => rest = &rest[start + end..],
            None => return result,
        }
    }
    result.push_str(rest);
    result
}

/// Lower case text; UTF-16 is recognised by its mark.
fn decode(data: &[u8]) -> String {
    let wide = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data[2..]
            .as_chunks()
            .0
            .iter()
            .map(|pair| unit(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    };
    let mut text = match data {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        _ => String::from_utf8_lossy(data).into_owned(),
    };
    text.make_ascii_lowercase();
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(imdb: Option<&str>, tmdb: Option<u32>, tvdb: Option<u32>) -> Ids {
        Ids {
            imdb: imdb.map(str::to_owned),
            tmdb,
            tvdb,
        }
    }

    #[test]
    fn known_forms() {
        for (text, expected) in [
            (
                "<tvshow><uniqueid type=\"tvdb\" default=\"true\">73545</uniqueid>\n<uniqueid type='imdb'> tt0407362 </uniqueid><UniqueID type=\"tmdb\">1972</uniqueid>",
                ids(Some("tt0407362"), Some(1972), Some(73545)),
            ),
            (
                "<movie><imdbid>tt0111161</imdbid><tmdbid>278</tmdbid>",
                ids(Some("tt0111161"), Some(278), None),
            ),
            (
                "<movie><id>tt0111161</id>",
                ids(Some("tt0111161"), None, None),
            ),
            ("<movie><id>278</id>", Ids::default()),
            (
                "https://www.imdb.com/title/tt0111161/?ref_=x",
                ids(Some("tt0111161"), None, None),
            ),
            (
                "https://www.themoviedb.org/tv/1396-breaking-bad",
                ids(None, Some(1396), None),
            ),
            (
                "https://www.themoviedb.org/movie/278",
                ids(None, Some(278), None),
            ),
            // The tag wins over the link, the first tag over later ones.
            (
                "imdb.com/title/tt0000002 <imdbid>tt0000001</imdbid><imdbid>tt0000003</imdbid>",
                ids(Some("tt0000001"), None, None),
            ),
            // A person's id is not the title's.
            (
                "<actor><name>A</name><tmdbid>5</tmdbid></actor><tmdbid>6</tmdbid>",
                ids(None, Some(6), None),
            ),
            ("<actor><tmdbid>5</tmdbid>", Ids::default()),
            ("<uniqueid type=\"imdb\"", Ids::default()),
            (
                "<uniqueid type=\"imdb\">&#116;t0111161</uniqueid>",
                Ids::default(),
            ),
            (
                "<tmdbid>0</tmdbid><tmdbid>99999999999</tmdbid>",
                Ids::default(),
            ),
            ("", Ids::default()),
        ] {
            assert_eq!(read_ids(text.as_bytes()), expected, "{text}");
        }
    }

    #[test]
    fn utf16_files() {
        let mut data = vec![0xff, 0xfe];
        data.extend(
            "<imdbid>tt0111161</imdbid>"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        assert_eq!(read_ids(&data).imdb.as_deref(), Some("tt0111161"));
    }

    #[test]
    fn nothing_behind_the_limit_and_no_half_numbers() {
        let tag = "<tmdbid>123456</tmdbid>";
        let mut data = vec![b' '; MAX_BYTES];
        data.extend(tag.bytes());
        assert_eq!(read_ids(&data), Ids::default());
        // The limit falls inside the number.
        let mut data = vec![b' '; MAX_BYTES - 11];
        data.extend(tag.bytes());
        assert_eq!(read_ids(&data), Ids::default());
        data[..tag.len()].copy_from_slice(tag.as_bytes());
        assert_eq!(read_ids(&data).tmdb, Some(123456));
    }

    #[test]
    fn broken_data_does_not_panic() {
        for length in 0..200u32 {
            let data: Vec<u8> = (0..length).map(|at| (at * 37 + length) as u8).collect();
            read_ids(&data);
            read_ids(&[b"<uniqueid type=\"tmdb\">".as_slice(), &data].concat());
        }
    }
}
