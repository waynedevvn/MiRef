//! Blob transfer over one QUIC bi stream per request.
//!
//! Storage is abstracted behind [`BlobIo`] / [`BlobSink`] / [`BlobSource`]:
//! - On native, [`FsBlobIo`] wraps a path-based [`BlobStore`], appending to
//!   `<final>.part` so interrupted downloads resume, closing and verifying with
//!   blake3 on a blocking thread, and renaming atomically into place.
//! - On web (and other streaming sinks), chunks are hashed incrementally via
//!   `blake3::Hasher` as they arrive so nothing blocks at the end.

use crate::rt::Instant;
use crate::wire::{self, BlobReq, BlobResp};
use crate::{Events, MaybeSend, MaybeSendSync, SyncEvent};
use anyhow::{Result, bail};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, oneshot};

#[cfg(not(target_arch = "wasm32"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
#[cfg(target_arch = "wasm32")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

const CHUNK: usize = 256 * 1024;
/// Sub-slice size per QUIC write on wasm32 so software AES-GCM encryption and `WebSocket.send`
/// yield to a browser macrotask before blocking the main thread.
#[cfg(target_arch = "wasm32")]
const WEB_WRITE_SLICE: usize = 32 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Final state passed to [`BlobSink::finish`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkOutcome {
    /// All `total` bytes arrived (and matched blake3 if streaming-verified). Commit the blob.
    Complete,
    /// Transfer was interrupted before `total` bytes; keep partial data if resumable, else discard.
    Interrupted,
    /// Transfer was corrupt or invalid (oversize or hash mismatch); discard partial data.
    Discard,
}

/// Streaming destination for one incoming blob download.
pub trait BlobSink: MaybeSend {
    /// Whether this sink verifies the full blake3 hash itself inside `finish(Complete)`
    /// (true for resumable native `.part` files; false for streaming sinks where `fetch`
    /// updates a `blake3::Hasher` per chunk).
    fn verifies_on_finish(&self) -> bool {
        false
    }
    /// Write the next received chunk.
    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> BoxFuture<'a, Result<()>>;
    /// Finalize or abort the download.
    fn finish(self: Box<Self>, outcome: SinkOutcome) -> BoxFuture<'static, Result<()>>;
}

/// Streaming source for one outgoing blob response.
pub trait BlobSource: MaybeSend {
    fn total(&self) -> u64;
    fn offset(&self) -> u64;
    /// Read up to `buf.len()` bytes; returning `Ok(0)` signals EOF.
    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> BoxFuture<'a, Result<usize>>;
}

/// Storage backend for blobs (native filesystem or browser IndexedDB).
pub trait BlobIo: MaybeSendSync + 'static {
    fn has(&self, board: &str, hash: &str) -> bool;
    /// Byte offset already downloaded for this blob (0 if not resumable or absent).
    fn partial_len(&self, board: &str, hash: &str) -> BoxFuture<'static, u64> {
        let _ = (board, hash);
        Box::pin(async { 0 })
    }
    /// Open a sink to receive bytes for `(board, hash)` starting at `offset` up to `total`.
    fn open_sink(&self, board: &str, hash: &str, offset: u64, total: u64) -> BoxFuture<'static, Result<Box<dyn BlobSink>>>;
    /// Open a source to serve `(board, hash)` starting at `offset` (or `None` if unavailable).
    fn open_source(&self, board: &str, hash: &str, offset: u64) -> BoxFuture<'static, Result<Option<Box<dyn BlobSource>>>> {
        let _ = (board, hash, offset);
        Box::pin(async { Ok(None) })
    }
    /// Fetch the kept blob `(board, hash)` from `url`, open it ([`crate::open_kept_blob`]) and store it, all away from
    /// this thread; resolves with its plain size. `None`: this store has no such place. Browsers only.
    fn fetch_elsewhere(&self, board: &str, hash: &str, url: &str, key: &[u8; 32], id: &[u8; 16], max_bytes: u64)
        -> Option<BoxFuture<'static, std::result::Result<u64, Elsewhere>>>
    {
        let _ = (board, hash, url, key, id, max_bytes);
        None
    }
}

/// Why [`BlobIo::fetch_elsewhere`] brought nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elsewhere {
    /// The address is over: ask for a new one.
    Expired,
    /// Too large to hold in one piece: read it in pieces instead.
    Large,
    Failed,
}

/// The peer does not have the blob (or may not serve it to us).
#[derive(Debug)]
pub struct Missing;

/// The peer sent bytes that do not hash to the requested blob.
#[derive(Debug)]
pub struct Corrupt;

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("peer does not have the blob")
    }
}
impl std::fmt::Display for Corrupt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("blob failed blake3 verification")
    }
}
impl std::error::Error for Missing {}
impl std::error::Error for Corrupt {}

/// A peer may only resume from bytes this device already has, inside the blob.
fn check_resume(hash: &str, have: u64, offset: u64, total: u64) -> Result<()> {
    if offset > have || offset > total {
        bail!("blob {hash}: peer resumes at {offset} but we have {have} of {total} bytes");
    }
    Ok(())
}

pub async fn fetch(conn: Connection, board: String, hash: String, store: Arc<dyn BlobIo>, events: Events) -> Result<()> {
    if store.has(&board, &hash) {
        return Ok(());
    }
    let have = store.partial_len(&board, &hash).await;

    let (mut send, mut recv) = conn.open_bi().await?;
    wire::write(&mut send, &BlobReq { board: board.clone(), hash: hash.clone(), offset: have }).await?;
    send.finish()?;
    let (total, offset) = match wire::read::<BlobResp>(&mut recv).await? {
        BlobResp::Ok { total, offset } => (total, offset),
        BlobResp::Missing => return Err(Missing.into()),
    };
    check_resume(&hash, have, offset, total)?;

    let mut sink = store.open_sink(&board, &hash, offset, total).await?;
    let verifies_on_finish = sink.verifies_on_finish();
    if !verifies_on_finish && offset != 0 {
        let _ = sink.finish(SinkOutcome::Discard).await;
        bail!("blob {hash}: non-zero offset {offset} for non-resumable sink");
    }
    let mut hasher = (!verifies_on_finish).then(blake3::Hasher::new);

    let mut done = offset;
    let mut buf = vec![0u8; CHUNK];
    let mut last = Instant::now();
    events.send(SyncEvent::BlobProgress { board: board.clone(), hash: hash.clone(), done, total });
    loop {
        let read = match recv.read(&mut buf).await {
            Ok(Some(n)) => n,
            Ok(None) => break,
            Err(e) => {
                let _ = sink.finish(SinkOutcome::Interrupted).await;
                return Err(e.into());
            }
        };
        if let Some(h) = &mut hasher {
            h.update(&buf[..read]);
        }
        if let Err(e) = sink.write(&buf[..read]).await {
            let _ = sink.finish(SinkOutcome::Interrupted).await;
            return Err(e);
        }
        done += read as u64;
        if done > total {
            break;
        }
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            events.send(SyncEvent::BlobProgress { board: board.clone(), hash: hash.clone(), done, total });
        }
    }

    if done != total {
        let outcome = if done > total { SinkOutcome::Discard } else { SinkOutcome::Interrupted };
        let _ = sink.finish(outcome).await;
        bail!("blob {hash}: stream ended at {done} of {total} bytes");
    }
    events.send(SyncEvent::BlobProgress { board: board.clone(), hash: hash.clone(), done, total });

    if let Some(h) = hasher {
        if h.finalize().to_hex().as_str() != hash {
            let _ = sink.finish(SinkOutcome::Discard).await;
            return Err(Corrupt.into());
        }
    }
    sink.finish(SinkOutcome::Complete).await?;
    Ok(())
}

/// Answer one blob request. `may_serve(board, hash)` asks the node actor whether
/// serving is enabled and the requesting peer is a member of that board (and, on
/// nodes that serve only what they announced, whether `hash` was announced).
/// `limit` caps how many blobs this node sends at once (web); the rest wait and
/// re-check `may_serve` once a permit is acquired.
///
/// Returns `Some((board, hash))` only when the whole blob was sent and the peer
/// acknowledged every byte (`stopped()` yields `None`); a request answered with
/// `Missing`, a stream the peer stopped and a lost connection return `None` or an error.
pub async fn serve(
    mut send: SendStream,
    mut recv: RecvStream,
    store: Arc<dyn BlobIo>,
    may_serve: impl Fn(String, String) -> oneshot::Receiver<bool>,
    limit: Option<Arc<Semaphore>>,
) -> Result<Option<(String, String)>> {
    let req: BlobReq = wire::read(&mut recv).await?;
    let mut allowed = crate::valid_hash(&req.hash)
        && crate::valid_board_id(&req.board)
        && may_serve(req.board.clone(), req.hash.clone()).await.unwrap_or(false)
        && store.has(&req.board, &req.hash);
    // held until the peer has read everything
    let _permit = match (&limit, allowed) {
        (Some(limit), true) => Some(limit.clone().acquire_owned().await?),
        _ => None,
    };
    if _permit.is_some() {
        allowed = may_serve(req.board.clone(), req.hash.clone()).await.unwrap_or(false)
            && store.has(&req.board, &req.hash);
    }
    let source = if allowed { store.open_source(&req.board, &req.hash, req.offset).await.ok().flatten() } else { None };
    let Some(mut source) = source else {
        wire::write(&mut send, &BlobResp::Missing).await?;
        send.finish()?;
        return Ok(None);
    };
    let total = source.total();
    let offset = source.offset();
    wire::write(&mut send, &BlobResp::Ok { total, offset }).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut sent = 0u64;
    loop {
        let n = source.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        #[cfg(target_arch = "wasm32")]
        {
            for slice in buf[..n].chunks(WEB_WRITE_SLICE) {
                send.write_all(slice).await?;
                // Yield to a browser macrotask so QUIC packet encryption/sending never accumulates
                // into a long task on the main thread.
                crate::rt::sleep(Duration::ZERO).await;
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        send.write_all(&buf[..n]).await?;
        sent += n as u64;
    }
    if sent != total - offset {
        bail!("blob {} changed while sending", req.hash);
    }
    send.finish()?;
    // keep the stream until the peer has read everything; `Some(code)` = the peer stopped it
    if !matches!(send.stopped().await, Ok(None)) {
        return Ok(None);
    }
    Ok(Some((req.board, req.hash)))
}

// ------------------------------------------------------------ native fs adapter

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod fs {
    use super::*;
    use crate::BlobStore;
    use anyhow::Context;
    use std::path::{Path, PathBuf};
    use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

    pub fn part_path(path: &Path) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(".part");
        PathBuf::from(s)
    }

    pub struct FsBlobIo {
        store: Arc<dyn BlobStore>,
    }

    impl FsBlobIo {
        pub fn new(store: Arc<dyn BlobStore>) -> Self {
            Self { store }
        }
    }

    impl BlobIo for FsBlobIo {
        fn has(&self, board: &str, hash: &str) -> bool {
            self.store.has(board, hash)
        }

        fn partial_len(&self, board: &str, hash: &str) -> BoxFuture<'static, u64> {
            let path = self.store.path(board, hash);
            let part = part_path(&path);
            Box::pin(async move {
                if let Some(dir) = path.parent() {
                    let _ = tokio::fs::create_dir_all(dir).await;
                }
                tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0)
            })
        }

        fn open_sink(&self, board: &str, hash: &str, offset: u64, _total: u64) -> BoxFuture<'static, Result<Box<dyn BlobSink>>> {
            let store = self.store.clone();
            let path = store.path(board, hash);
            let part = part_path(&path);
            let board = board.to_owned();
            let hash = hash.to_owned();
            Box::pin(async move {
                if let Some(dir) = path.parent() {
                    tokio::fs::create_dir_all(dir).await?;
                }
                let mut file = tokio::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part).await?;
                file.set_len(offset).await?;
                file.seek(std::io::SeekFrom::Start(offset)).await?;
                Ok(Box::new(FileBlobSink { store, board, hash, path, part, file }) as Box<dyn BlobSink>)
            })
        }

        fn open_source(&self, board: &str, hash: &str, req_offset: u64) -> BoxFuture<'static, Result<Option<Box<dyn BlobSource>>>> {
            let path = self.store.path(board, hash);
            Box::pin(async move {
                let Ok(mut file) = tokio::fs::File::open(&path).await else {
                    return Ok(None);
                };
                let total = file.metadata().await?.len();
                let offset = if req_offset <= total { req_offset } else { 0 };
                file.seek(std::io::SeekFrom::Start(offset)).await?;
                Ok(Some(Box::new(FileBlobSource { file, total, offset }) as Box<dyn BlobSource>))
            })
        }
    }

    struct FileBlobSink {
        store: Arc<dyn BlobStore>,
        board: String,
        hash: String,
        path: PathBuf,
        part: PathBuf,
        file: tokio::fs::File,
    }

    impl BlobSink for FileBlobSink {
        fn verifies_on_finish(&self) -> bool {
            true
        }

        fn write<'a>(&'a mut self, chunk: &'a [u8]) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                self.file.write_all(chunk).await?;
                Ok(())
            })
        }

        fn finish(mut self: Box<Self>, outcome: SinkOutcome) -> BoxFuture<'static, Result<()>> {
            Box::pin(async move {
                match outcome {
                    SinkOutcome::Discard => {
                        let _ = self.file.flush().await;
                        drop(self.file);
                        let _ = tokio::fs::remove_file(&self.part).await;
                        Ok(())
                    }
                    SinkOutcome::Interrupted => {
                        let _ = self.file.flush().await;
                        let _ = self.file.sync_all().await;
                        drop(self.file);
                        Ok(())
                    }
                    SinkOutcome::Complete => {
                        self.file.flush().await?;
                        self.file.sync_all().await?;
                        drop(self.file);
                        let check = self.part.clone();
                        let actual = tokio::task::spawn_blocking(move || -> Result<String> {
                            let f = std::fs::File::open(&check)?;
                            Ok(blake3::Hasher::new().update_reader(f)?.finalize().to_hex().to_string())
                        })
                        .await
                        .context("hash task")??;
                        if actual != self.hash {
                            let _ = tokio::fs::remove_file(&self.part).await;
                            return Err(Corrupt.into());
                        }
                        if let Err(e) = tokio::fs::rename(&self.part, &self.path).await {
                            // another writer (e.g. a Drive pull) may have placed it meanwhile
                            if self.store.has(&self.board, &self.hash) {
                                let _ = tokio::fs::remove_file(&self.part).await;
                            } else {
                                return Err(e.into());
                            }
                        }
                        Ok(())
                    }
                }
            })
        }
    }

    struct FileBlobSource {
        file: tokio::fs::File,
        total: u64,
        offset: u64,
    }

    impl BlobSource for FileBlobSource {
        fn total(&self) -> u64 {
            self.total
        }
        fn offset(&self) -> u64 {
            self.offset
        }
        fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> BoxFuture<'a, Result<usize>> {
            Box::pin(async move { Ok(self.file.read(buf).await?) })
        }
    }
}

#[cfg(test)]
mod resume_tests {
    use super::check_resume;

    #[test]
    fn peer_offsets_past_our_bytes_or_the_blob_are_refused() {
        assert!(check_resume("h", 0, 0, 10).is_ok());
        assert!(check_resume("h", 4, 4, 10).is_ok());
        assert!(check_resume("h", 4, 0, 10).is_ok(), "restart from zero is fine");
        assert!(check_resume("h", 10, 10, 10).is_ok());
        assert!(check_resume("h", 4, 5, 10).is_err(), "gap the sink would never fill");
        assert!(check_resume("h", 20, 12, 10).is_err(), "offset past the end");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod serve_tests {
    use super::*;
    use crate::wire::BlobReq;
    use iroh::endpoint::presets;
    use iroh::{Endpoint, EndpointAddr};
    use std::collections::HashMap;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Mutex;

    type Blobs = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    #[derive(Default)]
    struct MemIo(Blobs);

    struct MemSink(Blobs, String, Vec<u8>);

    struct MemSource(Vec<u8>, usize);

    impl BlobSink for MemSink {
        fn write<'a>(&'a mut self, chunk: &'a [u8]) -> BoxFuture<'a, Result<()>> {
            self.2.extend_from_slice(chunk);
            Box::pin(async { Ok(()) })
        }
        fn finish(self: Box<Self>, outcome: SinkOutcome) -> BoxFuture<'static, Result<()>> {
            if outcome == SinkOutcome::Complete {
                self.0.lock().unwrap().insert(self.1, self.2);
            }
            Box::pin(async { Ok(()) })
        }
    }

    impl BlobSource for MemSource {
        fn total(&self) -> u64 {
            self.0.len() as u64
        }
        fn offset(&self) -> u64 {
            0
        }
        fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> BoxFuture<'a, Result<usize>> {
            let n = buf.len().min(self.0.len() - self.1);
            buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
            self.1 += n;
            Box::pin(async move { Ok(n) })
        }
    }

    impl BlobIo for MemIo {
        fn has(&self, _board: &str, hash: &str) -> bool {
            self.0.lock().unwrap().contains_key(hash)
        }
        fn open_sink(&self, _board: &str, hash: &str, _offset: u64, _total: u64) -> BoxFuture<'static, Result<Box<dyn BlobSink>>> {
            let sink = MemSink(self.0.clone(), hash.to_owned(), Vec::new());
            Box::pin(async move { Ok(Box::new(sink) as Box<dyn BlobSink>) })
        }
        fn open_source(&self, _board: &str, hash: &str, _offset: u64) -> BoxFuture<'static, Result<Option<Box<dyn BlobSource>>>> {
            let data = self.0.lock().unwrap().get(hash).cloned();
            Box::pin(async move { Ok(data.map(|d| Box::new(MemSource(d, 0)) as Box<dyn BlobSource>)) })
        }
    }

    async fn bind() -> Endpoint {
        Endpoint::builder(presets::Minimal).alpns(vec![crate::ALPN.to_vec()]).bind().await.unwrap()
    }

    /// `serve` reports a blob only once the peer has read all of it; a refused request
    /// and a stream the peer stops halfway report nothing.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs real network sockets (run outside the sandbox)"]
    async fn serve_reports_only_whole_acknowledged_blobs() {
        let data: Vec<u8> = (0..8 * 1024 * 1024u32).map(|i| (i * 11 % 251) as u8).collect();
        let hash = blake3::hash(&data).to_hex().to_string();
        let server_io = Arc::new(MemIo::default());
        server_io.0.lock().unwrap().insert(hash.clone(), data);
        let (server, client) = (bind().await, bind().await);
        let port = server.bound_sockets()[0].port();
        let addr = EndpointAddr::new(server.id()).with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));

        let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
        {
            let (server, store) = (server.clone(), server_io.clone() as Arc<dyn BlobIo>);
            let limit = Some(Arc::new(Semaphore::new(2)));
            tokio::spawn(async move {
                let conn = server.accept().await.unwrap().accept().unwrap().await.unwrap();
                while let Ok((send, recv)) = conn.accept_bi().await {
                    let (store, limit, done_tx) = (store.clone(), limit.clone(), done_tx.clone());
                    tokio::spawn(async move {
                        let ask = |board: String, _hash: String| {
                            let (tx, rx) = oneshot::channel();
                            let _ = tx.send(board != "refused");
                            rx
                        };
                        let _ = done_tx.send(serve(send, recv, store, ask, limit).await.ok().flatten());
                    });
                }
            });
        }
        let conn = client.connect(addr, crate::ALPN).await.unwrap();
        let next = async |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Option<(String, String)>>| {
            tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("serve finished").unwrap()
        };

        // 1. a whole download is reported once
        let (etx, _erx) = std::sync::mpsc::channel();
        let client_io = Arc::new(MemIo::default());
        fetch(conn.clone(), "b".into(), hash.clone(), client_io.clone(), Events::new_std(etx)).await.unwrap();
        assert!(client_io.has("b", &hash));
        assert_eq!(next(&mut done_rx).await, Some(("b".into(), hash.clone())));

        // 2. a refused request is not
        let (etx, _erx) = std::sync::mpsc::channel();
        let err = fetch(conn.clone(), "refused".into(), hash.clone(), Arc::new(MemIo::default()), Events::new_std(etx)).await;
        assert!(err.unwrap_err().is::<Missing>());
        assert_eq!(next(&mut done_rx).await, None);

        // 3. a peer that stops reading halfway is not
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        wire::write(&mut send, &BlobReq { board: "b".into(), hash: hash.clone(), offset: 0 }).await.unwrap();
        send.finish().unwrap();
        assert!(matches!(wire::read::<BlobResp>(&mut recv).await.unwrap(), BlobResp::Ok { .. }));
        let mut buf = vec![0u8; 64 * 1024];
        recv.read_exact(&mut buf).await.unwrap();
        recv.stop(7u32.into()).unwrap();
        assert_eq!(next(&mut done_rx).await, None);
        assert!(tokio::time::timeout(Duration::from_millis(500), done_rx.recv()).await.is_err(), "one report per request");
    }

    /// A request that queued behind the upload semaphore must re-check `may_serve` once it
    /// acquires a permit so `set_serve(false)`, `leave`, or peer revocation yields `Missing`,
    /// while an already-unauthorized request fails fast without waiting on the semaphore.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs real network sockets (run outside the sandbox)"]
    async fn queued_serve_rechecks_may_serve_after_permit() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let data: Vec<u8> = (0..64 * 1024u32).map(|i| (i * 13 % 251) as u8).collect();
        let hash = blake3::hash(&data).to_hex().to_string();
        let server_io = Arc::new(MemIo::default());
        server_io.0.lock().unwrap().insert(hash.clone(), data);
        let (server, client) = (bind().await, bind().await);
        let port = server.bound_sockets()[0].port();
        let addr = EndpointAddr::new(server.id()).with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));

        let limit = Arc::new(Semaphore::new(1));
        let serving = Arc::new(AtomicBool::new(true));
        let checks = Arc::new(AtomicUsize::new(0));
        let (check_tx, mut check_rx) = tokio::sync::mpsc::unbounded_channel();
        let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
        {
            let (server, store, limit, serving, checks) = (
                server.clone(),
                server_io.clone() as Arc<dyn BlobIo>,
                limit.clone(),
                serving.clone(),
                checks.clone(),
            );
            tokio::spawn(async move {
                let conn = server.accept().await.unwrap().accept().unwrap().await.unwrap();
                while let Ok((send, recv)) = conn.accept_bi().await {
                    let (store, limit, serving, checks, check_tx, done_tx) = (
                        store.clone(),
                        limit.clone(),
                        serving.clone(),
                        checks.clone(),
                        check_tx.clone(),
                        done_tx.clone(),
                    );
                    tokio::spawn(async move {
                        let ask = move |_board: String, _hash: String| {
                            let n = checks.fetch_add(1, Ordering::SeqCst) + 1;
                            let allowed = serving.load(Ordering::SeqCst);
                            let _ = check_tx.send((n, allowed));
                            let (tx, rx) = oneshot::channel();
                            let _ = tx.send(allowed);
                            rx
                        };
                        let _ = done_tx.send(serve(send, recv, store, ask, Some(limit)).await.ok().flatten());
                    });
                }
            });
        }
        let conn = client.connect(addr, crate::ALPN).await.unwrap();

        // Hold the sole upload permit so incoming authorized requests queue on the semaphore.
        let hold = limit.clone().acquire_owned().await.unwrap();

        // 1. Authorized request passes pre-check and parks on the semaphore.
        let (etx, _erx) = std::sync::mpsc::channel();
        let client_io = Arc::new(MemIo::default());
        let queued = tokio::spawn(fetch(
            conn.clone(),
            "b".into(),
            hash.clone(),
            client_io.clone(),
            Events::new_std(etx),
        ));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(10), check_rx.recv()).await.unwrap(),
            Some((1, true)),
            "pre-check should observe allowed = true"
        );
        // Still parked while the permit is held.
        assert!(tokio::time::timeout(Duration::from_millis(100), done_rx.recv()).await.is_err());

        // 2. Turn off serving / revoke peer while the request is queued.
        serving.store(false, Ordering::SeqCst);

        // 3. A new request while unauthorized must fail fast with Missing without waiting on `hold`.
        let (etx, _erx) = std::sync::mpsc::channel();
        let fast_err = tokio::time::timeout(
            Duration::from_secs(10),
            fetch(conn.clone(), "b".into(), hash.clone(), Arc::new(MemIo::default()), Events::new_std(etx)),
        )
        .await
        .expect("unauthorized request must not wait for semaphore");
        assert!(fast_err.unwrap_err().is::<Missing>());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(10), check_rx.recv()).await.unwrap(),
            Some((2, false)),
        );
        assert_eq!(tokio::time::timeout(Duration::from_secs(10), done_rx.recv()).await.unwrap(), Some(None));

        // 4. Release the permit: the queued request wakes, re-checks may_serve, and gets Missing.
        drop(hold);
        let queued_err = tokio::time::timeout(Duration::from_secs(10), queued).await.unwrap().unwrap();
        assert!(queued_err.unwrap_err().is::<Missing>());
        assert!(!client_io.has("b", &hash));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(10), check_rx.recv()).await.unwrap(),
            Some((3, false)),
            "post-acquire re-check must run and observe allowed = false"
        );
        assert_eq!(tokio::time::timeout(Duration::from_secs(10), done_rx.recv()).await.unwrap(), Some(None));
        assert_eq!(checks.load(Ordering::SeqCst), 3);
        assert_eq!(limit.available_permits(), 1, "permit must be released after Missing");
    }
}
