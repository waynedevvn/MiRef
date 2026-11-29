use anyhow::{Result, anyhow};
use ref_core::{notice, settings};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};

pub(crate) struct NoticeConfig {
    pub url: Option<String>,
    pub key: [u8; 32],
    pub platform: &'static str,
    pub version: Option<semver::Version>,
    pub state_path: PathBuf,
    pub settings_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refresh { Disabled { changed: bool }, NoSource { changed: bool }, Fetch { url: String, changed: bool } }

struct Inner {
    state: notice::NotifyState,
    cache: Vec<notice::Notice>,
    news_enabled: bool,
    last_sent_empty: bool,
    last_update: Option<settings::UpdateStatus>,
    in_flight: HashSet<String>,
    evaluator: Option<async_channel::Sender<()>>,
}

pub(crate) struct NoticeCenter {
    cfg: NoticeConfig,
    inner: Mutex<Inner>,
    write_error_logged: AtomicBool,
}

impl NoticeCenter {
    pub fn production(config_root: &Path) -> Self {
        let url = notice::NOTICE_URL.filter(|u| notice::url_allowed(u)).map(str::to_owned);
        Self::new(NoticeConfig {
            url,
            key: ref_core::update::RELEASE_PUBLIC_KEY,
            platform: if cfg!(target_os = "macos") { "macos" } else if cfg!(target_os = "windows") { "windows" } else { "linux" },
            version: notice::current_version(),
            state_path: config_root.join("notify-state.json"),
            settings_path: config_root.join("settings.json"),
        })
    }

    pub fn new(cfg: NoticeConfig) -> Self {
        let state = std::fs::read(&cfg.state_path).map(|bytes| notice::NotifyState::from_json(&bytes)).unwrap_or_default();
        let news_enabled = read_news(&cfg.settings_path);
        Self {
            cfg,
            inner: Mutex::new(Inner {
                state,
                cache: Vec::new(),
                news_enabled,
                last_sent_empty: true,
                last_update: None,
                in_flight: HashSet::new(),
                evaluator: None,
            }),
            write_error_logged: AtomicBool::new(false),
        }
    }

    pub fn begin_refresh(&self) -> Refresh {
        let enabled = read_news(&self.cfg.settings_path);
        let mut inner = self.inner.lock().unwrap();
        inner.news_enabled = enabled;
        if !enabled {
            let changed = !inner.last_sent_empty;
            inner.last_sent_empty = true;
            return Refresh::Disabled { changed };
        }
        let changed = inner.last_sent_empty && !notice::visible(&inner.cache, &inner.state, true).is_empty();
        let Some(url) = self.cfg.url.clone().filter(|u| notice::url_allowed(u)) else { return Refresh::NoSource { changed } };
        if self.cfg.key == [0; 32] { return Refresh::NoSource { changed }; }
        Refresh::Fetch { url, changed }
    }

    pub fn commit(&self, fetched: Result<Vec<u8>>) -> bool {
        let bytes = match fetched {
            Ok(bytes) if bytes.len() <= notice::MAX_NOTICE_BYTES => bytes,
            Ok(_) => { eprintln!("miref: notice document is too large"); return false; }
            Err(err) => { eprintln!("miref: notice fetch failed: {err:#}"); return false; }
        };
        let list = match notice::verify_with_key(&bytes, &self.cfg.key) {
            Ok(list) => notice::for_device(list, self.cfg.platform, self.cfg.version.as_ref()),
            Err(err) => { eprintln!("miref: notice verification failed: {err:#}"); return false; }
        };
        let mut inner = self.inner.lock().unwrap();
        inner.cache = list;
        true
    }

    pub fn dismiss(&self, id: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if !inner.cache.iter().any(|n| n.id() == id) || inner.state.is_dismissed(id) { return false; }
        inner.state.dismiss(id);
        self.save_state(&inner.state);
        true
    }

    pub fn broadcast_visible(&self) -> Vec<notice::Notice> {
        let mut inner = self.inner.lock().unwrap();
        let list = notice::visible(&inner.cache, &inner.state, inner.news_enabled);
        inner.last_sent_empty = list.is_empty();
        list
    }

    pub fn visible(&self) -> Vec<notice::Notice> {
        let inner = self.inner.lock().unwrap();
        notice::visible(&inner.cache, &inner.state, inner.news_enabled)
    }

    pub fn set_update(&self, status: &settings::UpdateStatus) {
        self.inner.lock().unwrap().last_update = Some(status.clone());
    }

    pub fn last_update(&self) -> Option<settings::UpdateStatus> {
        self.inner.lock().unwrap().last_update.clone()
    }

    pub fn set_evaluator(&self, tx: async_channel::Sender<()>) {
        self.inner.lock().unwrap().evaluator = Some(tx);
    }

    pub fn request_evaluate(&self) {
        let tx = self.inner.lock().unwrap().evaluator.clone();
        if let Some(tx) = tx {
            let _ = tx.try_send(());
        }
    }

    pub fn due_notes(&self, focused: bool, now_ms: u64, lang: &str) -> Vec<notice::OsNote> {
        let (updates_enabled, news_enabled) = read_toggles(&self.cfg.settings_path);
        let mut inner = self.inner.lock().unwrap();
        let mut notes = Vec::new();
        if let Some(status) = &inner.last_update
            && let Some(note) = notice::update_note(status, &inner.state, updates_enabled, focused)
            && !inner.in_flight.contains(&note.key)
        {
            inner.in_flight.insert(note.key.clone());
            notes.push(note);
        }
        let visible = notice::visible(&inner.cache, &inner.state, news_enabled);
        for note in notice::notice_notes(&visible, &inner.state, news_enabled, focused, now_ms, lang) {
            if !inner.in_flight.contains(&note.key) {
                inner.in_flight.insert(note.key.clone());
                notes.push(note);
            }
        }
        notes
    }

    pub fn delivered(&self, key: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.in_flight.remove(key);
        let changed = if let Some(version) = key.strip_prefix("update:") {
            if inner.state.update_notified(version) {
                false
            } else {
                inner.state.mark_update(version);
                true
            }
        } else if let Some(id) = key.strip_prefix("notice:") {
            if inner.state.notice_notified(id) {
                false
            } else {
                inner.state.mark_notice(id);
                true
            }
        } else {
            false
        };
        if changed {
            self.save_state(&inner.state);
        }
    }

    pub fn released(&self, key: &str) {
        self.inner.lock().unwrap().in_flight.remove(key);
    }

    fn save_state(&self, state: &notice::NotifyState) {
        let bytes = state.to_json();
        if let Err(err) = crate::store::atomic_write_strict(&self.cfg.state_path, &bytes) {
            if !self.write_error_logged.swap(true, Ordering::Relaxed) {
                eprintln!("miref: could not save notice state: {err}");
            }
        }
    }
}

pub(crate) fn fetch(url: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    let response = crate::updater::http_client(Some(url))?.get(url).timeout(std::time::Duration::from_secs(20)).send()?.error_for_status()?;
    let mut bytes = Vec::new();
    response.take((notice::MAX_NOTICE_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > notice::MAX_NOTICE_BYTES { return Err(anyhow!("notice document is too large")); }
    Ok(bytes)
}

fn read_toggles(path: &Path) -> (bool, bool) {
    let text = match std::fs::read_to_string(path) { Ok(s) => s, Err(_) => return (true, true) };
    let loaded = settings::Settings::from_json(&text);
    let flag = |key: &str| match loaded.get(key) { Some(settings::Value::Bool(v)) => *v, _ => true };
    (flag("notifyUpdates"), flag("notifyNews"))
}

fn read_news(path: &Path) -> bool {
    read_toggles(path).1
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) const KEY: [u8; 32] = [3,161,7,191,243,206,16,190,29,112,221,24,231,75,192,153,103,228,214,48,155,165,13,95,29,220,134,100,18,85,49,184];
    pub(crate) const VALID: &str = r#"{"notices":[{"body":{"en":"World"},"id":"test","level":"warning","title":{"en":"Hello"}}],"product":"MiRef","public_key_id":"miref-release-1","published_at":1,"schema":1,"signature":"WqUeFMBNAJ92Jl8dTFf98bPoSD25DmTcn3TH0cjfb+29rxbCY5Zmoz4r/fsvYANBUKahCXuypdwVGnup3MyDDA=="}"#;
    const EMPTY: &str = r#"{"notices":[],"product":"MiRef","public_key_id":"miref-release-1","published_at":1,"schema":1,"signature":"d6xJiMylGDJ6x1LcK0/WdFcnbBpi6yBSg71uoYCB/mbme5Jjw/744i1n+ssFO3l1UlAhWJ8aUBbmi64nMlSzBQ=="}"#;
    const INVALID: &str = r#"{"notices":[{"body":{"en":"World"},"id":"BAD","level":"warning","title":{"en":"Hello"}}],"product":"MiRef","public_key_id":"miref-release-1","published_at":1,"schema":1,"signature":"7Sdi5+o90cR+UMYmk8dZmiut3DXcxgQ+D3gzpji+18KF51/Btv+C8Lob2sVqP1/qy1Zp2hdSpFyyeaW5TctJBw=="}"#;
    pub(crate) fn center(path: &Path, url: Option<&str>, key: [u8; 32]) -> NoticeCenter {
        NoticeCenter::new(NoticeConfig { url: url.map(str::to_owned), key, platform: "macos", version: None, state_path: path.join("notify-state.json"), settings_path: path.join("settings.json") })
    }
    #[test]
    fn notices_dismissal_persists() {
        let dir = tempfile::tempdir().unwrap();
        let c = center(dir.path(), None, KEY);
        assert!(c.commit(Ok(VALID.into())));
        assert!(c.dismiss("test"));
        let next = center(dir.path(), None, KEY);
        assert!(next.commit(Ok(VALID.into())));
        assert!(next.visible().is_empty());
    }
    #[test]
    fn notices_failures_keep_cache_and_signed_empty_clears() {
        let dir = tempfile::tempdir().unwrap();
        let c = center(dir.path(), None, KEY);
        assert!(c.commit(Ok(VALID.into())));
        for value in [Err(anyhow!("network")), Ok(VALID.replace("World", "changed").into()), Ok(INVALID.into())] {
            assert!(!c.commit(value));
            assert_eq!(c.visible().len(), 1);
        }
        assert!(c.commit(Ok(EMPTY.into())));
        assert!(c.visible().is_empty());
    }
    #[test]
    fn notices_runtime_url_is_ignored() {
        if std::env::var_os("MIREF_NOTICE_TEST_CHILD").is_some() {
            let dir = tempfile::tempdir().unwrap();
            let c = NoticeCenter::production(dir.path());
            assert_eq!(c.cfg.url.as_deref(), notice::NOTICE_URL.filter(|u| notice::url_allowed(u)));
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "notices::tests::notices_runtime_url_is_ignored"])
            .env("MIREF_NOTICE_TEST_CHILD", "1")
            .env("MIREF_NOTICE_URL", "http://127.0.0.1:1/notice.json")
            .status().unwrap();
        assert!(status.success());
    }
    #[test]
    fn notices_source_and_toggle() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(center(dir.path(), None, KEY).begin_refresh(), Refresh::NoSource { changed: false });
        assert_eq!(center(dir.path(), Some("https://example.com/notice"), [0;32]).begin_refresh(), Refresh::NoSource { changed: false });
        let c = center(dir.path(), None, KEY);
        assert!(c.commit(Ok(VALID.into())));
        std::fs::write(dir.path().join("settings.json"), r#"{"notifyNews":false}"#).unwrap();
        assert!(matches!(c.begin_refresh(), Refresh::Disabled { .. }));
        assert!(c.visible().is_empty());
        std::fs::write(dir.path().join("settings.json"), r#"{"notifyNews":true}"#).unwrap();
        assert_eq!(c.begin_refresh(), Refresh::NoSource { changed: true });
        assert_eq!(c.visible().len(), 1);
    }

    #[test]
    fn os_delivery_receipts_in_flight_retry_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let c = center(dir.path(), None, KEY);
        let ready = settings::UpdateStatus::Ready {
            version: "0.3.0".into(),
            notes: "Bug fixes".into(),
        };
        c.set_update(&ready);

        // First evaluation returns the update note and marks it in flight.
        let notes = c.due_notes(false, 1_000, "en");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].key, "update:0.3.0");
        assert!(c.due_notes(false, 1_000, "en").is_empty());

        // Denied releases in-flight without saving; next evaluation retries.
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Denied("update:0.3.0".into()), &c);
        let retry = c.due_notes(false, 1_000, "en");
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].key, "update:0.3.0");

        // Failed behaves like Denied.
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Failed("update:0.3.0".into()), &c);
        let retry = c.due_notes(false, 1_000, "en");
        assert_eq!(retry.len(), 1);

        // Delivered saves state; current and restarted NoticeCenter stay silent.
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Delivered("update:0.3.0".into()), &c);
        assert!(c.due_notes(false, 1_000, "en").is_empty());

        let restarted = center(dir.path(), None, KEY);
        restarted.set_update(&ready);
        assert!(restarted.due_notes(false, 1_000, "en").is_empty());
    }

    #[test]
    fn warning_notice_receipts_and_independent_disk_toggles() {
        let dir = tempfile::tempdir().unwrap();
        let c = center(dir.path(), None, KEY);
        assert!(c.commit(Ok(VALID.into())));
        let avail = settings::UpdateStatus::Available {
            version: "0.4.0".into(),
            notes: "New release".into(),
            download_url: "https://miref.e18.us/".into(),
            changelog_url: String::new(),
        };
        c.set_update(&avail);

        // notifyUpdates off silences only the update note; warning notice still fires.
        std::fs::write(dir.path().join("settings.json"), r#"{"notifyUpdates":false,"notifyNews":true}"#).unwrap();
        let notes = c.due_notes(false, 1_000, "en");
        assert_eq!(notes.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(), vec!["notice:test"]);
        assert!(c.due_notes(false, 1_000, "en").is_empty());

        // Denied / Failed release notice:test for retry.
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Denied("notice:test".into()), &c);
        assert_eq!(c.due_notes(false, 1_000, "en").len(), 1);
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Failed("notice:test".into()), &c);

        // notifyNews off silences only notice notes; update note still fires.
        std::fs::write(dir.path().join("settings.json"), r#"{"notifyUpdates":true,"notifyNews":false}"#).unwrap();
        let notes = c.due_notes(false, 1_000, "en");
        assert_eq!(notes.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(), vec!["update:0.4.0"]);
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Failed("update:0.4.0".into()), &c);

        // Re-enable news, deliver notice:test, and confirm persistence across restart.
        std::fs::write(dir.path().join("settings.json"), r#"{"notifyUpdates":true,"notifyNews":true}"#).unwrap();
        let notes = c.due_notes(false, 1_000, "en");
        assert_eq!(
            notes.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(),
            vec!["update:0.4.0", "notice:test"]
        );
        crate::os_notify::handle_event(crate::os_notify::OsNoteEvent::Delivered("notice:test".into()), &c);

        let restarted = center(dir.path(), None, KEY);
        assert!(restarted.commit(Ok(VALID.into())));
        assert!(restarted.due_notes(false, 1_000, "en").is_empty());
    }
}
