//! Windows side of the in-app updater: the portable zip is unpacked beside the
//! install and swapped in by the new `nova.exe` after this process exits
//! (`crate::self_update`). Folders Nova can't write to (Program Files) can't
//! self-update: the release page opens instead.
use super::super::assets::{self, Choice};
use super::super::*;
use super::Handoff;
use nova_ui::backend_text as text;
use std::os::windows::process::CommandExt;

fn install_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(PathBuf::from)
}

pub(super) fn choose(release: &Release) -> Option<Choice> {
    assets::choose_windows_zip(&release.assets)
}

/// `<install>\.update-<tag>`, created now (which proves the folder is writable)
/// after sweeping leftovers of earlier attempts.
pub(super) fn work_dir(release: &Release) -> Option<PathBuf> {
    let install = install_dir()?;
    crate::self_update::cleanup(&install);
    let dir = install.join(crate::self_update::staging_name(&release.tag_name)?);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Unpack the verified zip next to itself and drop the archive.
pub(super) fn finish(choice: &Choice, dir: &std::path::Path) -> Result<(), &'static str> {
    let zip = dir.join(&choice.name);
    let result = crate::self_update::extract(&zip, dir);
    let _ = std::fs::remove_file(&zip);
    result.map_err(|error| {
        eprintln!("nova: update unpack failed: {error}");
        "verify"
    })
}

pub(super) fn permission_granted() -> bool {
    false
}

pub(super) fn open_permission_settings() -> bool {
    false
}

/// Start the new nova.exe as the swap helper, then quit so it can proceed.
pub(super) fn handoff(_choice: &Choice, dir: &std::path::Path) -> Handoff {
    let Some(install) = install_dir() else {
        return Handoff::Failed(text::tr(
            "Nova can't update itself here. The release page was opened.",
        ));
    };
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let started = std::process::Command::new(dir.join("nova.exe"))
        .current_dir(dir)
        .arg("--apply-update")
        .arg(dir)
        .arg(&install)
        .arg(std::process::id().to_string())
        .arg(crate::version::BASE)
        .creation_flags(DETACHED_PROCESS)
        .spawn();
    match started {
        Ok(_) => {
            let _ = slint::quit_event_loop();
            Handoff::Started(text::tr("Restarting Nova to finish the update…"))
        }
        Err(error) => {
            eprintln!("nova: could not start the update helper: {error}");
            Handoff::Failed(text::tr("Could not start the update. Try again."))
        }
    }
}
