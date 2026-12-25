//! Blobs over plain HTTPS for browsers (behind the web server's TLS, `--web-blobs`).
//!
//! A page that reads blobs over the relay decrypts every packet itself, on its one main thread; the browser's own
//! download does that work elsewhere and several times faster. What is served is the same ciphertext as on the keeper
//! protocol. The permission is a pass in the address: `<url>/<pass>/<blob id>`. A reader gets a pass over its keeper
//! connection, where its right to the board is checked; it ends after [`PASS_TTL_MS`].
use crate::{BlobGetStart, Keeper};
use anyhow::{Result, ensure};
use ref_keep::{decode_hex_exact, encode_hex};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};

/// How long a pass opens a board's blobs: somebody removed from the board keeps the ciphertext address this long.
pub const PASS_TTL_MS: u64 = 10 * 60 * 1000;
const MAX_HEAD: usize = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// A reader that takes nothing for this long is gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK: usize = 256 * 1024;
const MAX_READERS: usize = 512;
const TRAFFIC_EVERY: u64 = 1024 * 1024;

/// Makes and checks passes. The key lives as long as the process: after a restart readers ask for a new pass.
pub struct Passes {
    key: [u8; 32],
    url: String,
}

impl Passes {
    /// `url`: where the web server hands requests on to this listener, for example `https://miref.e18.us/pic`.
    pub fn new(url: &str) -> Result<Self> {
        let url = url.trim_end_matches('/');
        ensure!(url.starts_with("https://") || url.starts_with("http://127.0.0.1"), "--web-blobs-url must be https");
        Ok(Self { key: iroh::SecretKey::generate().to_bytes(), url: url.to_owned() })
    }

    fn mac(&self, until_ms: u64, keep: &[u8; 16]) -> [u8; 16] {
        let mut text = [0u8; 24];
        text[..8].copy_from_slice(&until_ms.to_be_bytes());
        text[8..].copy_from_slice(keep);
        let mut out = [0u8; 16];
        out.copy_from_slice(&blake3::keyed_hash(&self.key, &text).as_bytes()[..16]);
        out
    }

    /// The address of `keep`'s blobs, ending in a slash.
    pub fn address(&self, keep: &[u8; 16], now_ms: u64) -> String {
        let until = now_ms + PASS_TTL_MS;
        let mut pass = [0u8; 40];
        pass[..8].copy_from_slice(&until.to_be_bytes());
        pass[8..24].copy_from_slice(keep);
        pass[24..].copy_from_slice(&self.mac(until, keep));
        format!("{}/{}/", self.url, encode_hex(&pass))
    }

    fn check(&self, pass: &str, now_ms: u64) -> Option<[u8; 16]> {
        let pass: [u8; 40] = decode_hex_exact(pass).ok()?;
        let until = u64::from_be_bytes(pass[..8].try_into().ok()?);
        let keep: [u8; 16] = pass[8..24].try_into().ok()?;
        // `blake3::Hash` compares in constant time.
        let (given, right) = (pad(&pass[24..]), pad(&self.mac(until, &keep)));
        (blake3::Hash::from(given) == blake3::Hash::from(right) && until > now_ms).then_some(keep)
    }
}

fn pad(mac: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(mac);
    out
}

pub async fn serve(listener: TcpListener, passes: Arc<Passes>, keeper: Arc<Mutex<Keeper>>, mut shutdown: watch::Receiver<bool>) {
    let readers = Arc::new(Semaphore::new(MAX_READERS));
    loop {
        tokio::select! {
            changed = shutdown.changed() => if changed.is_err() || *shutdown.borrow() { break },
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(place) = Arc::clone(&readers).try_acquire_owned() else { continue };
                let (passes, keeper) = (Arc::clone(&passes), Arc::clone(&keeper));
                tokio::spawn(async move {
                    let _place = place;
                    let _ = answer(stream, passes, keeper).await;
                });
            }
        }
    }
}

async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).await.ok().filter(|n| *n > 0)?;
        head.extend_from_slice(&buf[..n]);
        if head.len() > MAX_HEAD { return None; }
    }
    String::from_utf8(head).ok()
}

/// `Range: bytes=N-`; any other range is read from the start (allowed by RFC 9110: the header may be ignored).
fn range_start(head: &str) -> u64 {
    head.lines().skip(1)
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .and_then(|(_, v)| v.trim().strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok())
        .unwrap_or(0)
}

const CORS: &str = "Access-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Range\r\nConnection: close\r\n";

async fn short(stream: &mut TcpStream, status: &str, more: &str) -> std::io::Result<()> {
    stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nCache-Control: no-store\r\n{more}{CORS}\r\n").as_bytes()).await?;
    stream.shutdown().await
}

async fn answer(mut stream: TcpStream, passes: Arc<Passes>, keeper: Arc<Mutex<Keeper>>) -> std::io::Result<()> {
    let Ok(Some(head)) = tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream)).await else { return Ok(()) };
    let mut words = head.lines().next().unwrap_or("").split(' ');
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    if method == "OPTIONS" {
        return short(&mut stream, "204 No Content", "Access-Control-Allow-Headers: Range\r\nAccess-Control-Max-Age: 86400\r\n").await;
    }
    if method != "GET" { return short(&mut stream, "405 Method Not Allowed", "").await; }
    let mut parts = path.trim_start_matches('/').split('/');
    let (pass, id, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
    let Some(keep) = passes.check(pass, crate::server::now_ms()) else {
        return short(&mut stream, "403 Forbidden", "").await;
    };
    let (Ok(id), None) = (decode_hex_exact::<16>(id), rest) else { return short(&mut stream, "404 Not Found", "").await };
    let offset = range_start(&head);
    let k = Arc::clone(&keeper);
    let start = tokio::task::spawn_blocking(move || {
        k.lock().expect("keeper mutex poisoned").begin_pass_get(&keep, &id, offset, crate::server::now_ms())
    }).await.map_err(std::io::Error::other)?;
    let (total, mut reader) = match start {
        BlobGetStart::Ok { total, reader, .. } => (total, reader),
        BlobGetStart::Missing => return short(&mut stream, "404 Not Found", "").await,
        BlobGetStart::Refused { why: ref_keep::wire::REASON_BUSY } => return short(&mut stream, "503 Service Unavailable", "").await,
        BlobGetStart::Refused { .. } => return short(&mut stream, "403 Forbidden", "").await,
    };
    let status = if offset == 0 { "200 OK".to_owned() } else {
        format!("206 Partial Content\r\nContent-Range: bytes {offset}-{}/{total}", total.saturating_sub(1))
    };
    stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\
        Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{CORS}\r\n", total - offset).as_bytes()).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut owed = 0u64;
    loop {
        let (r, b, read) = tokio::task::spawn_blocking(move || {
            let n = reader.read(&mut buf);
            (reader, buf, n)
        }).await.map_err(std::io::Error::other)?;
        (reader, buf) = (r, b);
        let sent = match read {
            Ok(0) | Err(_) => None,
            Ok(n) => matches!(tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(&buf[..n])).await, Ok(Ok(()))).then_some(n as u64),
        };
        owed += sent.unwrap_or(0);
        if owed >= TRAFFIC_EVERY || (sent.is_none() && owed > 0) {
            let (k, bytes) = (Arc::clone(&keeper), std::mem::take(&mut owed));
            let _ = tokio::task::spawn_blocking(move || {
                let _ = k.lock().expect("keeper mutex poisoned").record_board_traffic(&keep, bytes, crate::server::now_ms());
            }).await;
        }
        if sent.is_none() { break; }
    }
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_opens_one_board_until_it_ends_and_cannot_be_made_up() {
        let passes = Passes::new("https://example.com/pic/").unwrap();
        let (keep, now) = ([7u8; 16], 1_000_000);
        let address = passes.address(&keep, now);
        let pass = address.strip_prefix("https://example.com/pic/").unwrap().trim_end_matches('/').to_owned();
        assert_eq!(passes.check(&pass, now), Some(keep));
        assert_eq!(passes.check(&pass, now + PASS_TTL_MS), None, "over");
        for at in [0, 20, 60] {
            let mut other = pass.clone().into_bytes();
            other[at] = if other[at] == b'0' { b'1' } else { b'0' };
            assert_eq!(passes.check(std::str::from_utf8(&other).unwrap(), now), None, "changed at {at}");
        }
        assert_eq!(Passes::new("https://example.com/pic").unwrap().check(&pass, now), None, "another keeper's key");
        assert!(Passes::new("http://example.com/pic").is_err());
        assert_eq!(passes.check("", now), None);
    }

    #[test]
    fn a_range_says_where_to_go_on() {
        for (line, at) in [("Range: bytes=65552-", 65_552), ("range:bytes=0-", 0), ("Range: bytes=5-9", 0), ("X: y", 0)] {
            assert_eq!(range_start(&format!("GET /a/b HTTP/1.1\r\nHost: h\r\n{line}\r\n\r\n")), at, "{line}");
        }
    }
}
