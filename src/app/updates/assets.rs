//! Pure choices of the in-app updaters (Android APK, Windows zip): which release
#![allow(dead_code)] // each platform uses its own subset of the choices
//! asset fits the device, which URLs may be downloaded, what a published digest looks like.
//! Platform independent so the rules are unit-tested on desktop.
use super::{Asset, Deserialize, Serialize};

const DOWNLOAD_PREFIX: &str = "https://github.com/misobarisic/nova/releases/download/";
/// Releases are ~100 MB at most per APK; refuse anything absurd.
pub(super) const MAX_APK_BYTES: u64 = 512 * 1024 * 1024;

/// The APK picked for a device and what must hold for it to be accepted.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Choice {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lowercase hex SHA-256 when GitHub published a digest for the asset.
    pub sha256: Option<String>,
}

/// `Nova-Android-<variant>-<version>.apk` (`.github/scripts/package-android.py`).
fn variant_matches(name: &str, variant: &str) -> bool {
    name.strip_prefix("Nova-Android-")
        .and_then(|rest| rest.strip_prefix(variant))
        .is_some_and(|rest| rest.starts_with('-') && rest.ends_with(".apk"))
}

/// Is `Nova-Android-<variant>-<version>.apk` newer than the running `base`?
/// An APK that isn't is already installed (or older) and only takes space.
pub(super) fn apk_newer_than(name: &str, base: &str) -> bool {
    let version = name
        .strip_prefix("Nova-Android-")
        .and_then(|rest| rest.strip_suffix(".apk"))
        .and_then(|rest| rest.rsplit_once('-'))
        .and_then(|(_, version)| semver::Version::parse(version).ok());
    version
        .zip(semver::Version::parse(base).ok())
        .is_some_and(|(apk, current)| apk.cmp_precedence(&current).is_gt())
}

/// GitHub's `digest` field: `sha256:<64 hex>`. Anything else is ignored.
pub(super) fn parse_digest(digest: Option<&str>) -> Option<String> {
    let hex = digest?.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_lowercase())
}

/// First device ABI (in `Build.SUPPORTED_ABIS` order) that has its own APK,
/// else the universal one. Only first-party release URLs are accepted.
pub(super) fn choose_asset(assets: &[Asset], abis: &[String]) -> Option<Choice> {
    let usable = |variant: &str| {
        assets.iter().find(|a| {
            variant_matches(&a.name, variant)
                && a.url.starts_with(DOWNLOAD_PREFIX)
                && a.size > 0
                && a.size <= MAX_APK_BYTES
        })
    };
    let asset = abis
        .iter()
        .find_map(|abi| usable(abi))
        .or_else(|| usable("universal"))?;
    Some(Choice {
        name: asset.name.clone(),
        url: asset.url.clone(),
        size: asset.size,
        sha256: parse_digest(asset.digest.as_deref()),
    })
}

/// The portable Windows bundle, `Nova-Windows-x86_64-<version>.zip`
/// (`.github/scripts/package-windows.sh`).
pub(super) fn choose_windows_zip(assets: &[Asset]) -> Option<Choice> {
    let asset = assets.iter().find(|a| {
        a.name.starts_with("Nova-Windows-x86_64-")
            && a.name.ends_with(".zip")
            && a.url.starts_with(DOWNLOAD_PREFIX)
            && a.size > 0
            && a.size <= MAX_APK_BYTES
    })?;
    Some(Choice {
        name: asset.name.clone(),
        url: asset.url.clone(),
        size: asset.size,
        sha256: parse_digest(asset.digest.as_deref()),
    })
}

/// The AppImage for this CPU, `Nova-Linux-<arch>-<version>.AppImage`.
pub(super) fn choose_appimage(assets: &[Asset], arch: &str) -> Option<Choice> {
    let prefix = format!("Nova-Linux-{arch}-");
    let asset = assets.iter().find(|a| {
        a.name.starts_with(&prefix)
            && a.name.ends_with(".AppImage")
            && a.url.starts_with(DOWNLOAD_PREFIX)
            && a.size > 0
            && a.size <= MAX_APK_BYTES
    })?;
    Some(Choice {
        name: asset.name.clone(),
        url: asset.url.clone(),
        size: asset.size,
        sha256: parse_digest(asset.digest.as_deref()),
    })
}

/// Cache file name for a chosen asset: the release name, never a path.
pub(super) fn safe_file_name(name: &str) -> Option<&str> {
    ((name.ends_with(".apk") || name.ends_with(".zip") || name.ends_with(".AppImage"))
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
    .then_some(name)
}

/// Release notes as plain text for the dialog: markdown markers dropped,
/// bullets as dots, blank runs collapsed, bounded to `limit` characters.
pub(super) fn plain_notes(markdown: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut blank = true;
    for raw in markdown.lines() {
        let mut line = raw.trim().trim_start_matches('#').trim().to_string();
        if let Some(rest) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) {
            line = format!("• {rest}");
        }
        // `[text](url)` keeps its text only.
        while let (Some(open), Some(mid)) = (line.find('['), line.find("](")) {
            let Some(close) = line[mid..].find(')').map(|i| mid + i) else {
                break;
            };
            if open >= mid {
                break;
            }
            line = format!(
                "{}{}{}",
                &line[..open],
                &line[open + 1..mid],
                &line[close + 1..]
            );
        }
        let line = line.replace("**", "").replace("__", "").replace('`', "");
        if line.is_empty() {
            if !blank {
                out.push('\n');
            }
            blank = true;
            continue;
        }
        blank = false;
        out.push_str(&line);
        out.push('\n');
    }
    let out = out.trim().to_string();
    if out.chars().count() <= limit {
        return out;
    }
    let cut: String = out.chars().take(limit).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_apk_is_still_pending() {
        assert!(apk_newer_than(
            "Nova-Android-universal-0.0.74.apk",
            "0.0.73"
        ));
        assert!(apk_newer_than("Nova-Android-arm64-v8a-0.1.0.apk", "0.0.73"));
        assert!(!apk_newer_than(
            "Nova-Android-arm64-v8a-0.0.73.apk",
            "0.0.73"
        ));
        assert!(!apk_newer_than("Nova-Android-x86_64-0.0.72.apk", "0.0.73"));
        assert!(!apk_newer_than(
            "Nova-Android-universal-0.0.74.apk.part",
            "0.0.73"
        ));
        assert!(!apk_newer_than("junk.apk", "0.0.73"));
    }

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            url: format!("{DOWNLOAD_PREFIX}v1.0.0/{name}"),
            size: 1000,
            digest: None,
        }
    }

    fn abis(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn release_assets() -> Vec<Asset> {
        [
            "Nova-Android-universal-1.0.0.apk",
            "Nova-Android-arm64-v8a-1.0.0.apk",
            "Nova-Android-armeabi-v7a-1.0.0.apk",
            "Nova-Android-x86_64-1.0.0.apk",
            "Nova-Linux-1.0.0.deb",
        ]
        .map(asset)
        .to_vec()
    }

    #[test]
    fn device_abi_order_decides_and_universal_is_the_fallback() {
        let assets = release_assets();
        let pick = |list: &[&str]| choose_asset(&assets, &abis(list)).map(|c| c.name);
        assert_eq!(
            pick(&["arm64-v8a", "armeabi-v7a", "armeabi"]).as_deref(),
            Some("Nova-Android-arm64-v8a-1.0.0.apk")
        );
        // A 32-bit-preferring device must not be handed the 64-bit build.
        assert_eq!(
            pick(&["armeabi-v7a", "arm64-v8a"]).as_deref(),
            Some("Nova-Android-armeabi-v7a-1.0.0.apk")
        );
        assert_eq!(
            pick(&["x86_64", "arm64-v8a"]).as_deref(),
            Some("Nova-Android-x86_64-1.0.0.apk")
        );
        assert_eq!(
            pick(&["riscv64"]).as_deref(),
            Some("Nova-Android-universal-1.0.0.apk")
        );
        // `x86` must not match `x86_64`.
        assert_eq!(
            pick(&["x86"]).as_deref(),
            Some("Nova-Android-universal-1.0.0.apk")
        );
        let only_abi: Vec<_> = assets
            .iter()
            .filter(|a| !a.name.contains("universal"))
            .cloned()
            .collect();
        assert!(choose_asset(&only_abi, &abis(&["riscv64"])).is_none());
    }

    #[test]
    fn the_windows_zip_is_picked_by_name_and_url() {
        let mut assets = release_assets();
        assert!(choose_windows_zip(&assets).is_none());
        assets.push(asset("Nova-Windows-x86_64-1.0.0.zip"));
        assert_eq!(
            choose_windows_zip(&assets).unwrap().name,
            "Nova-Windows-x86_64-1.0.0.zip"
        );
        assets[5].url = "https://evil.example/Nova-Windows-x86_64-1.0.0.zip".into();
        assert!(choose_windows_zip(&assets).is_none());
    }

    #[test]
    fn the_appimage_matches_the_cpu() {
        let mut assets = release_assets();
        assets.push(asset("Nova-Linux-x86_64-1.0.0.AppImage"));
        assert_eq!(
            choose_appimage(&assets, "x86_64").unwrap().name,
            "Nova-Linux-x86_64-1.0.0.AppImage"
        );
        assert!(choose_appimage(&assets, "aarch64").is_none());
        assert!(choose_appimage(&release_assets(), "x86_64").is_none());
    }

    #[test]
    fn foreign_urls_and_odd_sizes_are_never_chosen() {
        let mut assets = release_assets();
        assets[1].url = "https://evil.example/Nova-Android-arm64-v8a-1.0.0.apk".into();
        assets[2].size = 0;
        let choice = choose_asset(&assets, &abis(&["arm64-v8a", "armeabi-v7a"])).unwrap();
        assert_eq!(choice.name, "Nova-Android-universal-1.0.0.apk");
        assets[0].size = MAX_APK_BYTES + 1;
        assert!(choose_asset(&assets, &abis(&["arm64-v8a"])).is_none());
    }

    #[test]
    fn notes_lose_markdown_and_are_bounded() {
        let md =
            "## What's new\n\n\n* **Faster** [search](https://x.y/z)\n- `fix` crash\n\nFull text";
        assert_eq!(
            plain_notes(md, 200),
            "What's new\n\n• Faster search\n• fix crash\n\nFull text"
        );
        assert_eq!(plain_notes("abcdef", 3), "abc…");
        assert_eq!(plain_notes("", 3), "");
    }

    #[test]
    fn digests_and_file_names_are_validated() {
        let hex = "ab".repeat(32);
        assert_eq!(
            parse_digest(Some(&format!("sha256:{hex}"))),
            Some(hex.clone())
        );
        assert_eq!(
            parse_digest(Some(&format!("sha256:{}", hex.to_uppercase()))),
            Some(hex)
        );
        assert_eq!(parse_digest(Some("sha256:abc")), None);
        assert_eq!(parse_digest(Some("md5:00")), None);
        assert_eq!(parse_digest(None), None);
        assert!(safe_file_name("Nova-Android-x86_64-1.0.0.apk").is_some());
        assert!(safe_file_name("Nova-Windows-x86_64-1.0.0.zip").is_some());
        assert!(safe_file_name("Nova-Linux-x86_64-1.0.0.AppImage").is_some());
        for bad in ["../x.apk", "a/b.apk", ".hidden.apk", "x.exe", "a b.apk"] {
            assert!(safe_file_name(bad).is_none(), "{bad}");
        }
    }
}
