//! Files of an Android device. They have addresses instead of paths, and only
//! the system's own storage says in them where a file lies.

/// Where something lies on the device's storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    /// `external_primary`, or a card's identifier in lower case: the names
    /// that the system's list of videos uses.
    pub volume: String,
    /// Folders and name with '/' between them, empty for the volume itself.
    pub path: String,
}

const PRIMARY: &str = "external_primary";

/// The place behind a `content://` address of a file or picked folder. `None`
/// for other applications, whose addresses say nothing.
pub fn spot(address: &str) -> Option<Spot> {
    let rest = address.strip_prefix("content://com.android.externalstorage.documents/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    let id = match parts[..] {
        ["tree", tree] => tree,
        ["document", file] | ["tree", _, "document", file] => file,
        _ => return None,
    };
    let id = decoded(id)?;
    let (root, path) = id.split_once(':')?;
    let path = path.trim_matches('/');
    let (volume, path) = match root {
        "primary" => (PRIMARY.to_owned(), path.to_owned()),
        // The shortcut that some pickers show for the Documents folder.
        "home" => (
            PRIMARY.to_owned(),
            format!("Documents/{path}").trim_matches('/').to_owned(),
        ),
        card => (card.to_lowercase(), path.to_owned()),
    };
    Some(Spot { volume, path })
}

/// The relative path of a single file for the parser: up to two folders above
/// it can hold the show's name and the season. `name` is what its provider
/// calls it.
pub fn near(address: &str, name: &str) -> String {
    // A name is one part of a path, whatever a provider sends.
    let name = file_name(name);
    let Some(spot) = spot(address) else {
        return name;
    };
    let parts: Vec<&str> = spot.path.split('/').collect();
    if name.is_empty() || parts.last() == Some(&name.as_str()) {
        return parts[parts.len().saturating_sub(3)..].join("/");
    }
    name
}

pub(crate) fn file_name(name: &str) -> String {
    name.replace(['/', '\\'], "_")
}

/// Undo the `%C5%A0` of an address.
fn decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'%' {
            let (digits, after) = rest.split_at_checked(2)?;
            bytes.extend(crate::types::unhex(std::str::from_utf8(digits).ok()?)?);
            rest = after;
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORAGE: &str = "content://com.android.externalstorage.documents/";

    #[test]
    fn the_place_behind_an_address() {
        let place =
            |rest: &str| spot(&format!("{STORAGE}{rest}")).map(|spot| (spot.volume, spot.path));
        let is = |volume: &str, path: &str| Some((volume.to_owned(), path.to_owned()));
        assert_eq!(
            place("tree/primary%3AMovies%2FOld"),
            is("external_primary", "Movies/Old")
        );
        assert_eq!(
            place("document/12AB-34CD%3ATV%2F%C5%A0.mkv"),
            is("12ab-34cd", "TV/Š.mkv")
        );
        assert_eq!(
            place("tree/primary%3AMovies/document/primary%3AMovies%2Fa.mkv"),
            is("external_primary", "Movies/a.mkv")
        );
        assert_eq!(place("tree/12AB-34CD%3A"), is("12ab-34cd", ""));
        assert_eq!(place("tree/home%3A"), is("external_primary", "Documents"));
        assert_eq!(
            place("tree/home%3ATV"),
            is("external_primary", "Documents/TV")
        );
        for other in [
            "tree/primary",
            "tree/primary%3",
            "tree/%FF%3A",
            "x/primary%3A",
            "",
        ] {
            assert_eq!(place(other), None, "{other}");
        }
        assert_eq!(spot("content://com.example/tree/primary%3AMovies"), None);
    }

    #[test]
    fn a_single_file_keeps_the_folders_that_name_its_show() {
        let near_one = |id: &str, name: &str| near(&format!("{STORAGE}document/{id}"), name);
        assert_eq!(
            near_one("primary%3ATV%2FLost%2FSeason%201%2F03.mkv", "03.mkv"),
            "Lost/Season 1/03.mkv"
        );
        assert_eq!(near_one("primary%3A03.mkv", "03.mkv"), "03.mkv");
        assert_eq!(near_one("primary%3AMovies%2F03.mkv", ""), "Movies/03.mkv");
        assert_eq!(
            near("content://media/external/video/media/7", "a/../b.mkv"),
            "a_.._b.mkv"
        );
    }
}
