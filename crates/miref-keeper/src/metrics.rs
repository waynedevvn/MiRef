//! Prometheus text metrics and lightweight HTTP `/metrics` endpoint (spec §14.5).

use crate::Keeper;
use ref_keep::wire::{
    REASON_BAD_REQUEST, REASON_BAD_SIGNATURE, REASON_BANNED, REASON_BUSY, REASON_LINK_EXPIRED,
    REASON_NO_WRITE, REASON_NOT_ALLOWED, REASON_NOT_KEPT, REASON_OVER_LIMIT, REASON_RATE_LIMITED,
    REASON_SIGN_IN_NEEDED, REASON_STALE_EPOCH, REASON_STALE_REV, REASON_TURNED_OFF,
};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const MAX_HTTP_REQ_BYTES: usize = 4096;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(2);

const REASON_SLOTS: usize = 16;
const REASON_OTHER_SLOT: usize = 15;

const ALL_REASONS: &[(u8, &str)] = &[
    (REASON_NOT_KEPT, "not_kept"),
    (REASON_NOT_ALLOWED, "not_allowed"),
    (REASON_LINK_EXPIRED, "link_expired"),
    (REASON_TURNED_OFF, "turned_off"),
    (REASON_BUSY, "busy"),
    (REASON_BANNED, "banned"),
    (REASON_STALE_REV, "stale_rev"),
    (REASON_STALE_EPOCH, "stale_epoch"),
    (REASON_NO_WRITE, "no_write"),
    (REASON_OVER_LIMIT, "over_limit"),
    (REASON_BAD_SIGNATURE, "bad_signature"),
    (REASON_SIGN_IN_NEEDED, "sign_in_needed"),
    (REASON_BAD_REQUEST, "bad_request"),
    (REASON_RATE_LIMITED, "rate_limited"),
];

/// Human-readable Prometheus label for a wire reason code.
pub fn reason_label(why: u8) -> &'static str {
    for &(code, name) in ALL_REASONS {
        if code == why {
            return name;
        }
    }
    "other"
}

fn reason_slot(why: u8) -> usize {
    if (1..=14).contains(&why) {
        why as usize
    } else {
        REASON_OTHER_SLOT
    }
}

/// Live counters and gauges exposed by `miref-keeper`.
pub struct Metrics {
    keeper: Arc<Mutex<Keeper>>,
    connections_open: AtomicU64,
    connections_accepted_total: AtomicU64,
    appends_total: AtomicU64,
    key_reg_total: AtomicU64,
    device_asks_total: AtomicU64,
    device_answers_total: AtomicU64,
    refusals: [AtomicU64; REASON_SLOTS],
}

impl Metrics {
    pub fn new(keeper: Arc<Mutex<Keeper>>) -> Self {
        Self {
            keeper,
            connections_open: AtomicU64::new(0),
            connections_accepted_total: AtomicU64::new(0),
            appends_total: AtomicU64::new(0),
            key_reg_total: AtomicU64::new(0),
            device_asks_total: AtomicU64::new(0),
            device_answers_total: AtomicU64::new(0),
            refusals: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    pub fn inc_connection_accepted(&self) {
        self.connections_accepted_total.fetch_add(1, Ordering::Relaxed);
        self.connections_open.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec_connection_open(&self) {
        let _ = self
            .connections_open
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| Some(v.saturating_sub(1)));
    }

    pub fn inc_append(&self) {
        self.appends_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_key_reg(&self) {
        self.key_reg_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_device_ask(&self) {
        self.device_asks_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_device_answer(&self) {
        self.device_answers_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_refusal(&self, why: u8) {
        self.refusals[reason_slot(why)].fetch_add(1, Ordering::Relaxed);
    }

    pub fn connections_open(&self) -> u64 {
        self.connections_open.load(Ordering::Relaxed)
    }

    pub fn connections_accepted_total(&self) -> u64 {
        self.connections_accepted_total.load(Ordering::Relaxed)
    }

    pub fn appends_total(&self) -> u64 {
        self.appends_total.load(Ordering::Relaxed)
    }

    pub fn refusals_for(&self, why: u8) -> u64 {
        self.refusals[reason_slot(why)].load(Ordering::Relaxed)
    }

    /// Render all spec §14.5 metrics in Prometheus text exposition format (0.0.4).
    pub fn render(&self, now_ms: u64) -> String {
        let (boards_total, boards_active, stored_bytes, disk_free, bytes_sent_month, r2_stats) = {
            let mut k = self.keeper.lock().expect("keeper mutex poisoned");
            k.evict_removed_boards();
            let list = k.list_boards();
            let total = list.len() as u64;
            let active = list.iter().filter(|b| !b.off).count() as u64;
            let st = k.storage_status();
            let sent = k.traffic_bytes(now_ms);
            let r2 = k.blob_tier_stats();
            (total, active, st.stored_bytes, st.disk_free_bytes.unwrap_or(0), sent, r2)
        };

        let mut out = String::with_capacity(2048);
        let _ = writeln!(out, "# HELP miref_keeper_boards Number of kept boards stored on this keeper.");
        let _ = writeln!(out, "# TYPE miref_keeper_boards gauge");
        let _ = writeln!(out, "miref_keeper_boards {boards_total}");

        let _ = writeln!(out, "# HELP miref_keeper_boards_active Number of active kept boards.");
        let _ = writeln!(out, "# TYPE miref_keeper_boards_active gauge");
        let _ = writeln!(out, "miref_keeper_boards_active {boards_active}");

        let _ = writeln!(out, "# HELP miref_keeper_stored_bytes Total bytes stored across all kept boards.");
        let _ = writeln!(out, "# TYPE miref_keeper_stored_bytes gauge");
        let _ = writeln!(out, "miref_keeper_stored_bytes {stored_bytes}");

        let _ = writeln!(out, "# HELP miref_keeper_disk_free_bytes Available bytes on the keeper data filesystem.");
        let _ = writeln!(out, "# TYPE miref_keeper_disk_free_bytes gauge");
        let _ = writeln!(out, "miref_keeper_disk_free_bytes {disk_free}");

        let _ = writeln!(out, "# HELP miref_keeper_bytes_sent_month Outbound bytes sent in the current UTC calendar month.");
        let _ = writeln!(out, "# TYPE miref_keeper_bytes_sent_month gauge");
        let _ = writeln!(out, "miref_keeper_bytes_sent_month {bytes_sent_month}");

        let _ = writeln!(out, "# HELP miref_keeper_connections_open Currently open QUIC connections.");
        let _ = writeln!(out, "# TYPE miref_keeper_connections_open gauge");
        let _ = writeln!(out, "miref_keeper_connections_open {}", self.connections_open());

        let _ = writeln!(out, "# HELP miref_keeper_connections_accepted_total Total QUIC connections accepted.");
        let _ = writeln!(out, "# TYPE miref_keeper_connections_accepted_total counter");
        let _ = writeln!(
            out,
            "miref_keeper_connections_accepted_total {}",
            self.connections_accepted_total()
        );

        let _ = writeln!(out, "# HELP miref_keeper_appends_total Total accepted append entries.");
        let _ = writeln!(out, "# TYPE miref_keeper_appends_total counter");
        let _ = writeln!(out, "miref_keeper_appends_total {}", self.appends_total());
        let _ = writeln!(out, "# HELP miref_keeper_key_reg_total Account key register calls.");
        let _ = writeln!(out, "# TYPE miref_keeper_key_reg_total counter");
        let _ = writeln!(out, "miref_keeper_key_reg_total {}", self.key_reg_total.load(Ordering::Relaxed));
        let _ = writeln!(out, "# HELP miref_keeper_device_asks_total Add-device requests started.");
        let _ = writeln!(out, "# TYPE miref_keeper_device_asks_total counter");
        let _ = writeln!(out, "miref_keeper_device_asks_total {}", self.device_asks_total.load(Ordering::Relaxed));
        let _ = writeln!(out, "# HELP miref_keeper_device_answers_total Add-device answers passed on.");
        let _ = writeln!(out, "# TYPE miref_keeper_device_answers_total counter");
        let _ = writeln!(out, "miref_keeper_device_answers_total {}", self.device_answers_total.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP miref_keeper_refusals_total Total refused or nacked requests by reason.");
        let _ = writeln!(out, "# TYPE miref_keeper_refusals_total counter");
        for &(code, name) in ALL_REASONS {
            let count = self.refusals[reason_slot(code)].load(Ordering::Relaxed);
            let _ = writeln!(out, "miref_keeper_refusals_total{{reason=\"{name}\"}} {count}");
        }
        let other = self.refusals[REASON_OTHER_SLOT].load(Ordering::Relaxed);
        if other > 0 {
            let _ = writeln!(out, "miref_keeper_refusals_total{{reason=\"other\"}} {other}");
        }

        if let Some(r2) = r2_stats {
            let _ = writeln!(out, "# HELP miref_keeper_r2_pending_uploads Committed blobs awaiting R2 upload confirmation.");
            let _ = writeln!(out, "# TYPE miref_keeper_r2_pending_uploads gauge");
            let _ = writeln!(out, "miref_keeper_r2_pending_uploads {}", r2.pending_uploads);

            let _ = writeln!(out, "# HELP miref_keeper_r2_failed_upload_attempts_total Total failed R2 upload or confirmation attempts.");
            let _ = writeln!(out, "# TYPE miref_keeper_r2_failed_upload_attempts_total counter");
            let _ = writeln!(out, "miref_keeper_r2_failed_upload_attempts_total {}", r2.failed_upload_attempts);

            let _ = writeln!(out, "# HELP miref_keeper_r2_exhausted_uploads Blobs that exhausted upload retries and remain pinned on disk.");
            let _ = writeln!(out, "# TYPE miref_keeper_r2_exhausted_uploads gauge");
            let _ = writeln!(out, "miref_keeper_r2_exhausted_uploads {}", r2.exhausted_uploads);

            let _ = writeln!(out, "# HELP miref_keeper_r2_local_cache_bytes Committed blob bytes currently cached on local disk.");
            let _ = writeln!(out, "# TYPE miref_keeper_r2_local_cache_bytes gauge");
            let _ = writeln!(out, "miref_keeper_r2_local_cache_bytes {}", r2.local_cache_bytes);
        }

        out
    }
}

/// Serve Prometheus text metrics over HTTP/1.1 on `listener` until `shutdown` fires.
pub async fn serve_http(listener: TcpListener, metrics: Arc<Metrics>, mut shutdown: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let metrics = Arc::clone(&metrics);
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(HTTP_IO_TIMEOUT, handle_http_conn(stream, metrics)).await;
                });
            }
        }
    }
}

async fn handle_http_conn(mut stream: TcpStream, metrics: Arc<Metrics>) {
    let mut buf = [0u8; MAX_HTTP_REQ_BYTES];
    let mut filled = 0usize;
    loop {
        match stream.read(&mut buf[filled..]).await {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                if buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") || filled == buf.len() {
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let req = std::str::from_utf8(&buf[..filled]).unwrap_or("");
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    if method == "GET" && (path == "/metrics" || path == "/") {
        let body = metrics.render(now_ms());
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes()).await;
    } else {
        let body = "not found\n";
        let resp = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes()).await;
    }
    let _ = stream.shutdown().await;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Limits;
    use tempfile::tempdir;

    #[test]
    fn render_contains_all_spec_14_5_metrics() {
        let dir = tempdir().unwrap();
        let keeper = Keeper::open(dir.path(), [1u8; 32], Limits::default(), 1_795_000_000_000).unwrap();
        let keeper = Arc::new(Mutex::new(keeper));
        let metrics = Metrics::new(keeper);

        metrics.inc_connection_accepted();
        metrics.inc_connection_accepted();
        metrics.dec_connection_open();
        metrics.inc_append();
        metrics.inc_refusal(REASON_NO_WRITE);
        metrics.inc_refusal(REASON_BANNED);
        metrics.inc_refusal(REASON_BANNED);

        let text = metrics.render(1_795_000_000_000);
        assert!(text.contains("miref_keeper_boards 0\n"));
        assert!(text.contains("miref_keeper_stored_bytes 0\n"));
        assert!(text.contains("miref_keeper_disk_free_bytes "));
        assert!(text.contains("miref_keeper_bytes_sent_month 0\n"));
        assert!(text.contains("miref_keeper_connections_open 1\n"));
        assert!(text.contains("miref_keeper_connections_accepted_total 2\n"));
        assert!(text.contains("miref_keeper_appends_total 1\n"));
        assert!(text.contains("miref_keeper_refusals_total{reason=\"no_write\"} 1\n"));
        assert!(text.contains("miref_keeper_refusals_total{reason=\"banned\"} 2\n"));
        assert!(!text.contains("miref_keeper_r2_"));
    }

    #[tokio::test]
    async fn http_endpoint_serves_metrics_and_404() {
        let dir = tempdir().unwrap();
        let keeper = Keeper::open(dir.path(), [2u8; 32], Limits::default(), 1_795_000_000_000).unwrap();
        let metrics = Arc::new(Metrics::new(Arc::new(Mutex::new(keeper))));
        metrics.inc_connection_accepted();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(serve_http(listener, Arc::clone(&metrics), rx));

        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(resp.contains("miref_keeper_connections_accepted_total 1\n"));

        let mut s2 = TcpStream::connect(addr).await.unwrap();
        s2.write_all(b"GET /nope HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).await.unwrap();
        assert!(resp2.starts_with("HTTP/1.1 404 Not Found\r\n"));

        let _ = tx.send(true);
        let _ = task.await;
    }
}
