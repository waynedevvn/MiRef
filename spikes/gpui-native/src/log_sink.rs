//! Rolling `<config_root>/logs/miref.log` (2 MiB + one `.old`), fed by errors, notices and shell logs (`#168`).
//! No `tracing` dependency: callers hand over plain lines. Capability fragments (`#t=…`), bearer tokens and
//! `token=`-style query values are stripped before anything reaches the disk.
// Entry points are called from main.rs glue (see the v2-desktop-cli-ini-log Summary).
#![allow(dead_code)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Size at which `miref.log` rotates to `miref.log.old`.
pub(crate) const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Longest single line written (longer lines are cut).
const MAX_LINE_BYTES: usize = 8 * 1024;

/// One log file with rotation. Process-wide use goes through [`write`] / [`read`].
pub(crate) struct Sink {
    path: PathBuf,
    max_bytes: u64,
}

impl Sink {
    pub(crate) fn new(dir: &Path, max_bytes: u64) -> Self {
        Self { path: dir.join("miref.log"), max_bytes }
    }

    fn old_path(&self) -> PathBuf {
        self.path.with_extension("log.old")
    }

    /// Append one redacted, timestamped line, rotating first when it would pass the cap.
    pub(crate) fn append(&self, line: &str, now_secs: u64) -> std::io::Result<()> {
        let mut text = format!("{} {}", utc_stamp(now_secs), redact(line.trim_end()));
        if text.len() > MAX_LINE_BYTES {
            let mut cut = MAX_LINE_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        text.push('\n');
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let size = fs::metadata(&self.path).map_or(0, |m| m.len());
        if size > 0 && size + text.len() as u64 > self.max_bytes {
            fs::rename(&self.path, self.old_path())?;
        }
        OpenOptions::new().create(true).append(true).open(&self.path)?.write_all(text.as_bytes())
    }

    /// The rotated file followed by the current one, at most `max_bytes` from the end.
    pub(crate) fn read(&self) -> Option<String> {
        let current = fs::read(&self.path).ok();
        let old = fs::read(self.old_path()).ok();
        if current.is_none() && old.is_none() {
            return None;
        }
        let mut bytes = old.unwrap_or_default();
        bytes.extend(current.unwrap_or_default());
        let start = bytes.len().saturating_sub(self.max_bytes as usize);
        let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
        // Start at a whole line when the head was cut.
        Some(match (start > 0, text.find('\n')) {
            (true, Some(nl)) => text[nl + 1..].to_owned(),
            _ => text,
        })
    }
}

static SINK: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();

/// Point the process log at `<config_root>/logs`. Before this runs, [`write`] keeps nothing.
pub(crate) fn init(config_root: &Path) {
    let slot = SINK.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sink::new(&config_root.join("logs"), MAX_LOG_BYTES));
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Append one line (capability fragments and tokens are stripped). Never fails the caller.
pub(crate) fn write(line: &str) {
    let Some(slot) = SINK.get() else { return };
    if let Some(sink) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = sink.append(line, now_secs());
    }
}

/// `eprintln!` plus the log file: the shell's log helper.
pub(crate) fn log(line: &str) {
    eprintln!("{line}");
    write(line);
}

/// Record every `Effect::Error` / `Effect::Notice` of one effect batch.
pub(crate) fn record_effects(effects: &[ref_core::Effect]) {
    for effect in effects {
        match effect {
            ref_core::Effect::Error(message) => write(&format!("error: {message}")),
            ref_core::Effect::Notice(message) => write(&format!("notice: {message}")),
            _ => {}
        }
    }
}

/// The current log text for the log viewer, if any.
pub(crate) fn read() -> Option<String> {
    let slot = SINK.get()?;
    slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.read()
}

/// `YYYY-MM-DD HH:MM:SS` UTC for a Unix time (civil-from-days, no time crate).
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Strip secrets: `#t=<cap>` fragments, `Bearer <token>`, and values of `token`/`key`/`secret`/`sig`-like
/// query or `name=value` pairs. The value runs to the next whitespace, `&`, quote or `#`.
pub(crate) fn redact(line: &str) -> String {
    const NAMES: [&str; 8] = ["#t=", "token=", "access_token=", "refresh_token=", "key=", "secret=", "sig=", "signature="];
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    'scan: while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        // Earliest secret marker in what is left.
        let mut best: Option<(usize, usize)> = None;
        for name in NAMES {
            let mut from = 0;
            while let Some(found) = lower[from..].find(name) {
                let at = from + found;
                // `key=` must start a name, not end one (`monkey=` stays, `api_key=` is caught by `_`).
                let starts = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric() || name.starts_with('#');
                if starts {
                    if best.is_none_or(|(b, _)| at < b) {
                        best = Some((at, name.len()));
                    }
                    break;
                }
                from = at + 1;
            }
        }
        if let Some(at) = lower.find("bearer ")
            && best.is_none_or(|(b, _)| at < b)
        {
            best = Some((at, "bearer ".len()));
        }
        let Some((at, len)) = best else {
            out.push_str(rest);
            break 'scan;
        };
        out.push_str(&rest[..at + len]);
        let value = &rest[at + len..];
        let end = value
            .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | '#' | ',' | ';' | ')'))
            .unwrap_or(value.len());
        if end > 0 {
            out.push_str("<redacted>");
        }
        rest = &value[end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_capabilities_and_tokens() {
        for (raw, want) in [
            ("open miref://b/abc#t=SECRETCAP done", "open miref://b/abc#t=<redacted> done"),
            ("Authorization: Bearer eyJhbGci.x.y", "Authorization: Bearer <redacted>"),
            ("GET /x?a=1&token=abc123&b=2", "GET /x?a=1&token=<redacted>&b=2"),
            ("api_key=zzz monkey=banana", "api_key=<redacted> monkey=banana"),
            ("plain line", "plain line"),
        ] {
            assert_eq!(redact(raw), want, "{raw}");
        }
    }

    #[test]
    fn rotates_at_the_cap_and_reads_old_then_new() {
        let dir = tempfile::tempdir().unwrap();
        let sink = Sink::new(dir.path(), 64);
        sink.append("first line that is long enough", 0).unwrap();
        sink.append("second line that is long enough", 86_400).unwrap();
        assert!(dir.path().join("miref.log.old").is_file(), "rotated once over 64 bytes");
        let text = sink.read().unwrap();
        assert!(text.ends_with("1970-01-02 00:00:00 second line that is long enough\n"), "{text}");
        assert!(text.len() <= 64);
        assert!(fs::metadata(dir.path().join("miref.log")).unwrap().len() <= 64);
    }

    #[test]
    fn stamps_utc_dates() {
        assert_eq!(utc_stamp(0), "1970-01-01 00:00:00");
        assert_eq!(utc_stamp(1_796_256_000 + 3_661), "2026-12-03 01:01:01");
    }
}
