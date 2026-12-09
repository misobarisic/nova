//! Linux AppImage side of the in-app updater. Only when `$APPIMAGE` names a
//! file: the new AppImage is downloaded beside it, checked, given the old
//! file's mode and renamed over it (replacing a running file is fine on Linux);
//! the dialog then offers a restart. Packaged installs (.deb) keep the notice.
use super::super::assets::{self, Choice};
use super::super::*;
use super::Handoff;
use nova_ui::backend_text as text;
use std::path::Path;

fn appimage() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("APPIMAGE")?);
    path.is_file().then_some(path)
}

pub(super) fn available() -> bool {
    appimage().is_some()
}

pub(super) fn choose(release: &Release) -> Option<Choice> {
    assets::choose_appimage(&release.assets, std::env::consts::ARCH)
}

/// The directory of `$APPIMAGE`: the download is a temp file beside it so the
/// final rename stays on one volume.
pub(super) fn work_dir(_release: &Release) -> Option<PathBuf> {
    appimage()?.parent().map(PathBuf::from)
}

/// The folder takes new files, the file itself can be replaced, and the new
/// copy fits beside the old one.
pub(super) fn preflight(choice: &Choice) -> Result<(), &'static str> {
    let file = appimage().ok_or(text::tr("Nova can't update itself here."))?;
    replaceable(&file, choice.size)
        .map_err(|r| r.message(text::tr("Not enough free disk space for the update.")))
}

pub(super) fn replaceable(file: &Path, size: u64) -> Result<(), super::preflight::Reason> {
    let dir = file.parent().ok_or(super::preflight::Reason::NotWritable)?;
    // Replacing means writing the directory entry, not the file; a read-only
    // file in a writable folder is fine, a read-only folder is not.
    super::preflight::check_dir(dir, size, 1)
}

pub(super) fn missing_permission() -> Option<&'static str> {
    None
}

pub(super) fn request_permission() -> bool {
    false
}

/// Hidden, per-process temp name beside the AppImage.
pub(super) fn stage_name(_name: &str) -> String {
    format!(".nova-update-{}.AppImage", std::process::id())
}

/// Only our own stale temp files: this directory is the user's.
pub(super) fn clean(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".nova-update-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Startup: temp files of a download that died with its process (quit or
/// crash mid-download). One still being written belongs to another running
/// copy and stays.
pub(super) fn sweep() {
    let Some(dir) = appimage().and_then(|file| file.parent().map(PathBuf::from)) else {
        return;
    };
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".nova-update-")
            && path.is_file()
            && super::preflight::untouched_for(&path, std::time::Duration::from_secs(60))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Replace `$APPIMAGE` with the verified temp file, keeping the old mode.
pub(super) fn finish(choice: &Choice, dir: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::PermissionsExt;
    let target = appimage().ok_or("download")?;
    let staged = dir.join(&choice.name);
    let mode = std::fs::metadata(&target)
        .map(|m| m.permissions().mode())
        .unwrap_or(0o755)
        | 0o111;
    let result = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode))
        .and_then(|()| std::fs::rename(&staged, &target));
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
        return Err("download");
    }
    Ok(())
}

pub(super) fn handoff(_choice: &Choice, _dir: &Path) -> Handoff {
    Handoff::Restart(text::tr(
        "Nova was updated. Restart to use the new version.",
    ))
}

/// Before opening storage: wait (bounded) for another process running the
/// same AppImage to exit. "Restart" starts the replaced AppImage and only then
/// quits this one, whose shutdown (cast, party, tracking) keeps `nova.redb`
/// locked for a while; a new process that opens the database first gets
/// "already open" and runs without storage (an empty library until the next
/// start). Matching on `$APPIMAGE` in `/proc/<pid>/environ` covers restarts
/// from older releases too, which pass nothing to the new process. A genuine
/// second copy could not open the database either, so waiting costs nothing
/// there beyond the bound.
pub(crate) fn wait_for_previous_instance() {
    let Some(own) = appimage() else { return };
    let own = own.as_os_str().as_encoded_bytes().to_vec();
    let me = std::process::id();
    let others = || -> Vec<u32> {
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| *pid != me)
            .filter(|pid| {
                std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|env| {
                    env.split(|b| *b == 0)
                        .filter_map(|var| var.strip_prefix(b"APPIMAGE="))
                        .any(|path| path == own.as_slice())
                })
            })
            .collect()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !others().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Start the (now new) AppImage with the same arguments and quit this one.
pub(super) fn restart() {
    let Some(file) = appimage() else { return };
    match std::process::Command::new(&file)
        .args(std::env::args_os().skip(1))
        .spawn()
    {
        Ok(_) => {
            let _ = slint::quit_event_loop();
        }
        Err(error) => eprintln!("nova: could not restart: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::preflight::Reason;
    use super::*;

    #[test]
    fn an_appimage_in_a_writable_dir_is_replaceable_and_a_gone_dir_is_not() {
        let dir = std::env::temp_dir().join(format!("nova-appimage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Nova.AppImage");
        std::fs::write(&file, b"old").unwrap();
        assert_eq!(replaceable(&file, 10), Ok(()));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(replaceable(&file, 10), Err(Reason::NotWritable));
    }

    #[cfg(unix)]
    #[test]
    fn finish_replaces_the_target_keeping_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("nova-appimage-fin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("Nova.AppImage");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o750)).unwrap();
        let staged = dir.join(".nova-update-1.AppImage");
        std::fs::write(&staged, b"new").unwrap();
        // `finish` reads $APPIMAGE; swap in the same rename it performs.
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() | 0o111;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::rename(&staged, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o751
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
