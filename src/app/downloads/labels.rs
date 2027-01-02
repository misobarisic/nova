//! What a download's state is called.
use super::*;

/// Download manifests from older builds may contain one of these fixed errors
/// already rendered in Croatian. Keep the persisted diagnostic language-free
/// going forward, and normalize legacy values when building the UI.
fn localized_download_error(error: &str) -> String {
    match error {
        "Download worker stopped unexpectedly."
        | "Radna dretva za preuzimanje neočekivano se zaustavila." => {
            text::tr("Download worker stopped unexpectedly.").to_string()
        }
        RESOLVER_RESELECT => text::tr(RESOLVER_RESELECT).to_string(),
        "Could not download this stream. Retry or check the addon configuration." => {
            text::tr("Could not download this stream. Retry or check the addon configuration.")
                .to_string()
        }
        "Downloaded file is missing." | "Preuzeta datoteka nedostaje." => {
            text::tr("Downloaded file is missing.").to_string()
        }
        "HTTP 429: download remained rate limited after retries"
        | "HTTP 429: server cooldown exceeds the download retry budget; try again later" => {
            text::tr(error).to_string()
        }
        _ => error.to_string(),
    }
}

impl DownloadCoordinator {
    pub(crate) fn status_text(job: &DownloadJob) -> String {
        if job.phase == DownloadPhase::Paused
            && let Some(reason) = job.offline.pause_reason.clone()
        {
            return text::tr(smart_offline::pause_text(reason)).into();
        }
        match job.phase {
            DownloadPhase::Queued => text::tr("Queued").into(),
            DownloadPhase::Resolving => text::tr("Preparing…").into(),
            DownloadPhase::Downloading => {
                let amount = match job.total_bytes {
                    Some(total) => format!(
                        " · {} / {} ({})",
                        format_bytes(job.bytes_downloaded),
                        format_bytes(total),
                        format_percent(job.bytes_downloaded, Some(total))
                    ),
                    None => match job.resource_progress {
                        Some((completed, total)) => format!(
                            " · {} ({})",
                            format_bytes(job.bytes_downloaded),
                            format_percent(completed, Some(total))
                        ),
                        None => format!(" · {}", format_bytes(job.bytes_downloaded)),
                    },
                };
                let speed = if job.bytes_per_second > 0 {
                    format!(" · {}", crate::download::format_speed(job.bytes_per_second))
                } else {
                    String::new()
                };
                format!("{}{amount}{speed}", text::tr("Downloading"))
            }
            DownloadPhase::Paused => text::tr("Paused").into(),
            // The file name is noise in the stream list (the row already
            // names the release); "Downloaded" is the whole story.
            DownloadPhase::Completed => text::tr("Downloaded").into(),
            DownloadPhase::Failed => job
                .error
                .as_deref()
                .map(localized_download_error)
                .unwrap_or_else(|| text::tr("Download failed").into()),
        }
    }

    pub(crate) fn action_kind(job: &DownloadJob) -> i32 {
        match job.phase {
            DownloadPhase::Queued | DownloadPhase::Resolving | DownloadPhase::Downloading => 1,
            DownloadPhase::Paused => 2,
            DownloadPhase::Failed => 3,
            DownloadPhase::Completed => 4,
        }
    }

    pub(crate) fn action_label(job: &DownloadJob) -> &'static str {
        match job.phase {
            DownloadPhase::Queued | DownloadPhase::Resolving | DownloadPhase::Downloading => {
                text::tr("Pause download")
            }
            DownloadPhase::Paused => text::tr("Resume download"),
            DownloadPhase::Failed => text::tr("Retry download"),
            DownloadPhase::Completed => text::tr("Play downloaded file"),
        }
    }

    /// Whether a download is queued or actively transferring. Drives the
    /// Android foreground service: active work keeps the process alive.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn has_active_work(&self) -> bool {
        let foreground = self.inner.foreground.load(Ordering::Acquire);
        let state = self.inner.state();
        state.active.is_some()
            || state.manifest.jobs.iter().any(|job| {
                matches!(
                    job.phase,
                    DownloadPhase::Queued | DownloadPhase::Resolving | DownloadPhase::Downloading
                ) && !headless_deferred(foreground, job)
            })
    }

    /// `(title, text)` for the background notification: how many downloads are
    /// pending/active and the overall progress of the active one.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn background_status(
        &self,
        mut protected: impl FnMut(&DownloadJob) -> bool,
    ) -> (String, String) {
        let state = self.inner.state();
        let active = state
            .manifest
            .jobs
            .iter()
            .find(|job| job.phase == DownloadPhase::Downloading)
            .or_else(|| {
                state
                    .manifest
                    .jobs
                    .iter()
                    .find(|job| job.phase == DownloadPhase::Resolving)
            });
        let pending = state
            .manifest
            .jobs
            .iter()
            .filter(|job| {
                matches!(
                    job.phase,
                    DownloadPhase::Queued | DownloadPhase::Resolving | DownloadPhase::Downloading
                )
            })
            .count();
        let title = text::downloading_files(pending);
        let text = match active {
            Some(job) => {
                let name = if protected(job) {
                    text::tr("Downloading").into()
                } else {
                    first_line(&job.display)
                };
                match job
                    .resource_progress
                    .or(job.total_bytes.map(|total| (job.bytes_downloaded, total)))
                {
                    Some((completed, total)) if total > 0 => {
                        format!("{name} · {}", format_percent(completed, Some(total)))
                    }
                    _ => name,
                }
            }
            None => text::tr("Preparing…").into(),
        };
        (title, text)
    }

    pub(crate) fn progress_fraction(job: &DownloadJob) -> f32 {
        job.resource_progress
            .or(job.total_bytes.map(|total| (job.bytes_downloaded, total)))
            .map(|(completed, total)| {
                if total == 0 {
                    1.0
                } else {
                    (completed as f64 / total as f64).clamp(0.0, 1.0) as f32
                }
            })
            .unwrap_or(0.0)
    }
}
