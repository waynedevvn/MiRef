//! Native desktop updater: verifies Ed25519 manifests, fetches real release notes,
//! stages verified updates through the platform host, or falls back to the verified download URL.
#[cfg(not(target_os = "linux"))]
use anyhow::Context;
use anyhow::{Result, ensure};
use ref_core::{settings::UpdateStatus, update::{self, VerifiedRelease}};
#[cfg(not(target_os = "linux"))]
use std::io::Read;
use std::time::Duration;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Decides which download progress reads reach the UI: a change of whole percent, or 250 ms since the
/// last one, and always the final 100% (the core reads received == total as "verifying").
#[cfg(any(not(target_os = "linux"), test))]
#[derive(Default)]
struct ProgressThrottle {
    last: Option<(u64, std::time::Instant)>,
}

#[cfg(any(not(target_os = "linux"), test))]
impl ProgressThrottle {
    fn admit(&mut self, received: u64, total: u64, now: std::time::Instant) -> bool {
        let percent = if total == 0 { 0 } else { received.saturating_mul(100) / total };
        let send = received >= total
            || self.last.is_none_or(|(last, at)| {
                percent != last || now.duration_since(at) >= Duration::from_millis(250)
            });
        if send {
            self.last = Some((percent, now));
        }
        send
    }
}

/// Result of invoking `ApplyUpdate` from the core.
pub enum ApplyOutcome {
    /// Native updater helper accepted handoff; the shell must flush boards and quit so it can swap files.
    QuitForRestart(Handoff),
    /// In-place replacement is not available; open the verified release download URL and update UI state.
    OpenDownload { url: String, status: UpdateStatus, error: Option<String> },
    /// No verified update could be applied.
    Failed(UpdateStatus),
}

/// A helper that has acknowledged readiness. A failed quit must stop it before the
/// user can exit normally, since the helper treats parent exit as permission to replace the app.
#[derive(Debug)]
pub struct Handoff {
    child: Option<std::process::Child>,
    stage: Option<tempfile::TempDir>,
    candidate: PathBuf,
}

impl Handoff {
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self { child: None, stage: None, candidate: PathBuf::new() }
    }

    pub fn proceed(mut self) -> Result<()> {
        let child = self.child.as_mut().unwrap();
        ensure!(child.try_wait()?.is_none(), "MiRefUpdater exited before restart");
        // The helper will clean the stage after it installs or rolls back.
        let _ = self.stage.take().unwrap().keep();
        self.child.take();
        Ok(())
    }
}

impl Drop for Handoff {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let stage = self.stage.take();
            let candidate = std::mem::take(&mut self.candidate);
            let _ = std::thread::Builder::new().name("miref-update-cancel".into()).spawn(move || {
                if child.wait().is_ok() {
                    // Only an acknowledged helper has reserved this token-specific sibling.
                    #[cfg(target_os = "macos")]
                    let _ = fs::remove_dir_all(candidate);
                    #[cfg(not(target_os = "macos"))]
                    let _ = fs::remove_file(candidate);
                }
                drop(stage);
            });
        }
    }
}

struct Prepared {
    release: VerifiedRelease,
    notes: String,
    stage: Option<tempfile::TempDir>,
}

/// Signed manifest bytes from `feed_url` (at most `MAX_MANIFEST_BYTES`).
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn fetch_manifest(feed_url: &str) -> Result<Vec<u8>> {
    let client = http_client(Some(feed_url))?;
    let response = client
        .get(feed_url)
        .send()
        .and_then(|r| r.error_for_status())
        .with_context(|| ref_core::i18n::tr("Could not reach the MiRef update feed.").into_owned())?;
    let mut bytes = Vec::new();
    response
        .take((update::MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| ref_core::i18n::tr("Could not read the update manifest.").into_owned())?;
    Ok(bytes)
}

/// The beta channel feed beside a stable feed: `update-studio-macos.json` → `update-studio-macos-beta.json`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn beta_feed(stable: &str) -> String {
    match stable.strip_suffix(".json") {
        Some(stem) => format!("{stem}-beta.json"),
        None => format!("{stable}-beta"),
    }
}

/// Manages staging cleanup, verification, download, and handoff to the native updater helper.
pub struct Updater {
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    root: PathBuf,
    /// Config root holding the settings file (`includeBetaUpdates`).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    config_root: PathBuf,
    prepared: Mutex<Option<Prepared>>,
}

impl Updater {
    /// Initialize updater storage under `<store_root>/updates` and clean stale staging folders.
    pub fn new(store_root: &Path) -> Self {
        let root = store_root.join("updates");
        let cleanup_root = root.clone();
        let _ = std::thread::Builder::new()
            .name("miref-updater-cleanup".into())
            .spawn(move || {
                let _ = cleanup_stale_stages(&cleanup_root);
            });
        Self { root, config_root: store_root.to_path_buf(), prepared: Mutex::new(None) }
    }

    /// The `includeBetaUpdates` setting (#172), read at each check so a change applies at once.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn include_beta(&self) -> bool {
        crate::store::setting_bool(&self.config_root, "includeBetaUpdates").unwrap_or(false)
    }

    /// Return a rollback failure status if `MiRefUpdater` just restored the previous version.
    pub fn rollback_status() -> Option<UpdateStatus> {
        if std::env::var("MIREF_UPDATE_ROLLED_BACK").is_ok_and(|v| v == "1") {
            Some(UpdateStatus::Failed(
                ref_core::i18n::tr("The update did not start correctly, so MiRef restored the previous version.").into_owned(),
            ))
        } else {
            None
        }
    }

    /// Notify the native updater helper that the updated app started and rendered healthily.
    pub fn report_health() {
        crate::platform::report_update_health();
    }

    /// Check the signed update feed, fetch real release notes, and stage a verified update
    /// when running from a writable installation (otherwise report verified download).
    pub fn check(&self, mut report: impl FnMut(UpdateStatus)) -> UpdateStatus {
        match self.check_inner(&mut report) {
            Ok(status) => status,
            Err(error) => {
                eprintln!("miref: update check failed: {error:#}");
                UpdateStatus::Failed(error.to_string())
            }
        }
    }

    fn check_inner(&self, report: &mut impl FnMut(UpdateStatus)) -> Result<UpdateStatus> {
        #[cfg(target_os = "linux")]
        {
            let _ = report;
            return Ok(UpdateStatus::Failed(
                "Automatic updates are not available on Linux. Download new releases manually.".into(),
            ));
        }
        #[cfg(not(target_os = "linux"))]
        {
        let override_feed = std::env::var("MIREF_UPDATE_FEED")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let stable_feed = override_feed.clone().unwrap_or_else(|| crate::platform::UPDATE_FEED.into());
        let platform = crate::platform::UPDATE_PLATFORM;
        if update::RELEASE_PUBLIC_KEY == [0; 32] {
            return Ok(UpdateStatus::Failed(
                ref_core::i18n::tr("Automatic update checks are disabled in this local build.").into_owned(),
            ));
        }
        // `includeBetaUpdates` (#172): the beta feed first, the stable feed when it cannot be read.
        let beta = override_feed.is_none() && self.include_beta();
        let bytes = match beta.then(|| fetch_manifest(&beta_feed(&stable_feed))) {
            Some(Ok(bytes)) => bytes,
            Some(Err(error)) => {
                crate::log_sink::log(&format!("miref: beta update feed unavailable, using stable: {error:#}"));
                fetch_manifest(&stable_feed)?
            }
            None => fetch_manifest(&stable_feed)?,
        };
        let Some(release) = update::verify_manifest(&bytes, update::current_build(), platform)
            .with_context(|| ref_core::i18n::tr("Could not verify the update manifest signature.").into_owned())?
        else {
            *self.prepared.lock().unwrap() = None;
            return Ok(UpdateStatus::UpToDate);
        };

        let notes = fetch_release_notes(&release).unwrap_or_else(|| release.notes.clone());

        if crate::platform::can_install_update_in_place() {
            let mut throttle = ProgressThrottle::default();
            let stage = crate::platform::stage_update(&self.root, &release, |received, total| {
                if throttle.admit(received, total, std::time::Instant::now()) {
                    report(UpdateStatus::Downloading {
                        version: update::version_label(&release.version),
                        received,
                        total,
                    });
                }
            })?;
            let version = update::version_label(&release.version);
            *self.prepared.lock().unwrap() = Some(Prepared {
                release,
                notes: notes.clone(),
                stage: Some(stage),
            });
            return Ok(UpdateStatus::Ready { version, notes });
        }

        let status = UpdateStatus::Available {
            version: update::version_label(&release.version),
            notes: notes.clone(),
            download_url: release.url.clone(),
            changelog_url: release.changelog_url.clone(),
        };
        *self.prepared.lock().unwrap() = Some(Prepared {
            release,
            notes,
            stage: None,
        });
        Ok(status)
        }
    }

    /// Apply a staged update via the native updater helper, or fall back to opening the verified download URL.
    pub fn apply(&self) -> ApplyOutcome {
        let prepared = self.prepared.lock().unwrap().take();
        let Some(mut prepared) = prepared else {
            return ApplyOutcome::Failed(UpdateStatus::Failed(
                ref_core::i18n::tr("No verified update is staged on this device. Check for updates again.").into_owned(),
            ));
        };

        if let Some(stage) = prepared.stage.take() {
            match crate::platform::apply_staged_update(stage.path(), &prepared.release) {
                Ok((child, candidate)) => {
                    return ApplyOutcome::QuitForRestart(Handoff {
                        child: Some(child),
                        stage: Some(stage),
                        candidate,
                    });
                }
                Err(error) => {
                    eprintln!("miref: in-place update failed: {error:#}");
                    // Keep the verified download accessible if the installed app folder became unwritable.
                    let url = prepared.release.url.clone();
                    let status = UpdateStatus::Available {
                        version: update::version_label(&prepared.release.version),
                        notes: prepared.notes.clone(),
                        download_url: url.clone(),
                        changelog_url: prepared.release.changelog_url.clone(),
                    };
                    *self.prepared.lock().unwrap() = Some(prepared);
                    return ApplyOutcome::OpenDownload { url, status, error: Some(error.to_string()) };
                }
            }
        }

        let url = prepared.release.url.clone();
        let status = UpdateStatus::Available {
            version: update::version_label(&prepared.release.version),
            notes: prepared.notes.clone(),
            download_url: url.clone(),
            changelog_url: prepared.release.changelog_url.clone(),
        };
        *self.prepared.lock().unwrap() = Some(prepared);
        ApplyOutcome::OpenDownload { url, status, error: None }
    }
}

pub(crate) fn http_client(custom_feed: Option<&str>) -> Result<reqwest::blocking::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let allowed_feed = custom_feed.map(str::to_owned);
    Ok(reqwest::blocking::Client::builder()
        .tls_backend_rustls()
        .user_agent("MiRef-Updater/1")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            let target = attempt.url().as_str();
            let ok = update::is_allowed_release_url(target)
                || allowed_feed.as_deref().is_some_and(|f| f == target);
            if attempt.previous().len() < 5 && ok {
                attempt.follow()
            } else {
                attempt.error("unsafe release redirect")
            }
        }))
        .build()?)
}

#[cfg(not(target_os = "linux"))]
fn fetch_release_notes(release: &VerifiedRelease) -> Option<String> {
    if !update::is_allowed_release_url(&release.changelog_url) {
        return None;
    }
    let client = http_client(None).ok()?;
    let response = client.get(&release.changelog_url).send().ok()?.error_for_status().ok()?;
    let mut bytes = Vec::new();
    response
        .take(update::MAX_NOTES_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let cleaned = update::clean_notes(&text);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn cleanup_stale_stages(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    ensure!(!fs::symlink_metadata(root)?.file_type().is_symlink(), "Invalid update directory");
    let canonical_root = root.canonicalize()?;
    let active = std::env::var_os("MIREF_UPDATE_HEALTH_DIR")
        .and_then(|p| PathBuf::from(p).canonicalize().ok());
    for entry in fs::read_dir(&canonical_root)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("stage-")
            || !entry.file_type()?.is_dir()
            || active.as_deref() == Some(entry.path().as_path())
        {
            continue;
        }
        crate::platform::cleanup_stale_update_mount(&entry.path())?;
        let _ = fs::remove_dir_all(entry.path());
    }
    Ok(())
}

#[cfg(test)]
mod throttle_tests {
    use super::ProgressThrottle;
    use std::time::{Duration, Instant};

    #[test]
    fn progress_is_sent_on_new_percent_or_after_250ms_and_always_at_the_end() {
        let (mut t, t0) = (ProgressThrottle::default(), Instant::now());
        assert!(t.admit(0, 1000, t0));
        assert!(!t.admit(5, 1000, t0 + Duration::from_millis(10)));
        assert!(t.admit(10, 1000, t0 + Duration::from_millis(20))); // 1%
        assert!(!t.admit(11, 1000, t0 + Duration::from_millis(30)));
        assert!(t.admit(11, 1000, t0 + Duration::from_millis(300))); // 250 ms passed
        assert!(t.admit(1000, 1000, t0 + Duration::from_millis(301))); // final 100%
    }

    #[test]
    fn beta_channel_reads_the_beta_feed_beside_stable_and_follows_the_setting() {
        assert_eq!(
            super::beta_feed("https://miref.e18.us/update-studio-macos.json"),
            "https://miref.e18.us/update-studio-macos-beta.json"
        );
        let dir = tempfile::tempdir().unwrap();
        let updater = super::Updater::new(dir.path());
        assert!(!updater.include_beta(), "off by default");
        std::fs::write(dir.path().join("settings.json"), r#"{"includeBetaUpdates":true}"#).unwrap();
        assert!(updater.include_beta());
    }
}
