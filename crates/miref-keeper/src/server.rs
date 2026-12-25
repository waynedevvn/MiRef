//! Network server for `miref-keeper` speaking ALPN `e18keep/1` over iroh (spec §7, §14).

use crate::account::{
    AccountConfig, AccountVerifier, CERTS_REFRESH_INTERVAL, CERTS_RETRY_INTERVAL, VerifyError,
};
use crate::blob_r2::{R2BlobBackend, R2Config};
use crate::blobs::{BlobBackend, DiskBlobBackend};
use crate::board::{Caller, Target};
use crate::limits::{AccountsMode, Limits};
use crate::metrics::{self, Metrics};
use crate::{BlobGetStart, BlobPutStart, Keeper};
use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::endpoint::{Connection, Incoming, QuicTransportConfig, RecvStream, SendStream, VarInt, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use ref_keep::wire::{
    self as kwire, BlobGet, BlobGetResp, BlobPassResp, BlobPut, BlobPutResp, BlobReq, FromKeeper,
    REASON_BAD_REQUEST, REASON_BANNED, REASON_BUSY, REASON_LINK_EXPIRED, REASON_NOT_ALLOWED,
    REASON_OK, REASON_RATE_LIMITED, REASON_SIGN_IN_NEEDED, REASON_TURNED_OFF, ToKeeper,
};
use ref_keep::{ALPN_KEEP, encode_hex};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// Largest `e18keep/1` control frame accepted (two 64 MiB snapshots for `PutV2` + 256 KiB record + envelope).
/// The server caps it lower with [`Limits::max_control_frame`].
pub const MAX_KEEPER_FRAME: u32 = 129 * 1024 * 1024;
/// Frame bodies grow in steps of this size as bytes arrive (never sized from the prefix alone).
const READ_CHUNK: usize = 64 * 1024;
const MAX_BLOB_REQ_FRAME: u32 = 4096;
const CONN_OUTBOX_CAP: usize = 1024;
const MAX_CONCURRENT_BLOBS_PER_CONN: usize = 32;
const BLOB_IO_CHUNK: usize = 64 * 1024;
const TRAFFIC_FLUSH_CHUNK: u64 = 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PURGE_INTERVAL: Duration = Duration::from_secs(3600);
/// How often add-device requests past their time are ended.
const DEVICE_TICK: Duration = Duration::from_secs(5);
/// How often in-memory counters (use, traffic) are written to disk.
const FLUSH_INTERVAL: Duration = Duration::from_secs(60);

/// Configuration for starting [`KeeperServer`].
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub key_path: PathBuf,
    pub relay_url: Option<String>,
    pub bind_udp: Option<u16>,
    pub limits: Limits,
    pub metrics_addr: Option<SocketAddr>,
    /// Blobs for browsers over HTTPS (`crate::web_blobs`): the loopback address to listen on, and the public address
    /// the web server hands on to it.
    pub web_blobs: Option<(SocketAddr, String)>,
    /// Required when `limits.accounts == AccountsMode::Required`.
    pub account: Option<AccountConfig>,
    /// Optional R2 blob tier (`--r2 <file>`, off by default).
    pub r2: Option<R2Config>,
}

/// Running keeper server handle.
pub struct KeeperServer {
    ep: Endpoint,
    node_id: [u8; 32],
    addr_str: String,
    relay_url: Option<RelayUrl>,
    metrics: Arc<Metrics>,
    metrics_bound: Option<SocketAddr>,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
    metrics_task: Option<JoinHandle<()>>,
    web_blobs_task: Option<JoinHandle<()>>,
    web_blobs_bound: Option<SocketAddr>,
    certs_task: Option<JoinHandle<()>>,
    r2_backend: Option<Arc<R2BlobBackend>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime: Option<SystemTime>,
    ino: u64,
}

struct ConnHandle {
    node: [u8; 32],
    account: Option<[u8; 16]>,
    /// The Hello of this connection had `cap_device_add()`.
    device_cap: bool,
    tx: mpsc::Sender<Vec<u8>>,
    boards: HashSet<[u8; 16]>,
    conn: Connection,
}

#[derive(Default)]
struct Hub {
    conns: HashMap<u64, ConnHandle>,
    node_conns: HashMap<[u8; 32], Vec<u64>>,
}

struct SharedState {
    root: PathBuf,
    keeper: Arc<Mutex<Keeper>>,
    account_verifier: Option<Arc<AccountVerifier>>,
    hub: Mutex<Hub>,
    blobs: Arc<dyn crate::blobs::BlobBackend>,
    bans_stamp: Mutex<Option<FileStamp>>,
    metrics: Arc<Metrics>,
    next_conn_id: AtomicU64,
    max_conns_per_node: usize,
    max_control_frame: u32,
    passes: Option<Arc<crate::web_blobs::Passes>>,
}

struct PlannedDelivery {
    target: DeliveryTarget,
    keep: Option<[u8; 16]>,
    is_opened: bool,
    is_refused: bool,
    encoded: Vec<u8>,
}

enum DeliveryTarget {
    Caller,
    Node([u8; 32]),
    Account { account: [u8; 16], except: [u8; 32] },
    Subscribers(Vec<[u8; 32]>),
}

impl KeeperServer {
    /// Load/create key, open storage, bind iroh endpoint (`e18keep/1`), and start serving.
    pub async fn start(cfg: ServerConfig) -> Result<Self> {
        let key = load_or_create_key(&cfg.key_path)?;
        let node_id = *key.public().as_bytes();
        let max_conns_per_node = cfg.limits.max_conns_per_node.max(1) as usize;
        let max_control_frame = cfg.limits.clone().clamped().max_control_frame().min(MAX_KEEPER_FRAME);
        let account_verifier = match cfg.limits.accounts {
            AccountsMode::Off => None,
            AccountsMode::Required => {
                let acc_cfg = cfg
                    .account
                    .as_ref()
                    .ok_or_else(|| anyhow!("account configuration is required when --accounts required"))?;
                let verifier = Arc::new(AccountVerifier::from_config(acc_cfg)?);
                if verifier.uses_remote_certs()
                    && let Err(e) = verifier.refresh_certs().await
                {
                    eprintln!("miref-keeper: initial Google certs fetch failed: {e:#}");
                }
                Some(verifier)
            }
        };
        let (blobs, r2_backend): (Arc<dyn BlobBackend>, Option<Arc<R2BlobBackend>>) = match cfg.r2 {
            Some(r2_cfg) => {
                let r2 = Arc::new(R2BlobBackend::open(&cfg.data_dir, r2_cfg)?);
                let dyn_b: Arc<dyn BlobBackend> = Arc::clone(&r2) as Arc<dyn BlobBackend>;
                (dyn_b, Some(r2))
            }
            None => (Arc::new(DiskBlobBackend::new(&cfg.data_dir)), None),
        };
        let keeper = Keeper::with_backend(&cfg.data_dir, node_id, cfg.limits, blobs, now_ms())?;
        let blobs = keeper.blob_backend();
        let keeper = Arc::new(Mutex::new(keeper));
        let metrics = Arc::new(Metrics::new(Arc::clone(&keeper)));

        let ep = bind_endpoint(cfg.relay_url.as_deref(), cfg.bind_udp, key).await?;

        let relay_parsed = match cfg.relay_url.as_deref() {
            Some("n0") | Some("default") | None => None,
            Some(url) => Some(url.parse::<RelayUrl>().map_err(|e| anyhow!("bad relay url {url}: {e}"))?),
        };
        let addr_str = match cfg.relay_url.as_deref() {
            Some(relay) => format!("{}@{relay}", ep.id()),
            None => {
                let port = first_udp_port(&ep).unwrap_or(0);
                format!("{}@127.0.0.1:{port}", ep.id())
            }
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let certs_task = account_verifier
            .as_ref()
            .filter(|v| v.uses_remote_certs())
            .map(|v| tokio::spawn(run_certs_refresh_loop(Arc::clone(v), shutdown_rx.clone())));

        let (metrics_bound, metrics_task) = if let Some(addr) = cfg.metrics_addr {
            let listener = TcpListener::bind(addr)
                .await
                .with_context(|| format!("binding metrics listener on {addr}"))?;
            let bound = listener.local_addr()?;
            let task = tokio::spawn(metrics::serve_http(
                listener,
                Arc::clone(&metrics),
                shutdown_rx.clone(),
            ));
            (Some(bound), Some(task))
        } else {
            (None, None)
        };

        let (mut passes, mut web_blobs_task, mut web_blobs_bound) = (None, None, None);
        if let Some((addr, url)) = &cfg.web_blobs {
            let made = Arc::new(crate::web_blobs::Passes::new(url)?);
            let listener = TcpListener::bind(addr).await.with_context(|| format!("binding web blobs listener on {addr}"))?;
            web_blobs_bound = Some(listener.local_addr()?);
            web_blobs_task = Some(tokio::spawn(crate::web_blobs::serve(
                listener, Arc::clone(&made), Arc::clone(&keeper), shutdown_rx.clone(),
            )));
            passes = Some(made);
        }

        let initial_stamp = file_stamp(&cfg.data_dir.join("bans.json"));
        let shared = Arc::new(SharedState {
            root: cfg.data_dir,
            keeper,
            account_verifier,
            hub: Mutex::new(Hub::default()),
            blobs,
            bans_stamp: Mutex::new(initial_stamp),
            metrics: Arc::clone(&metrics),
            next_conn_id: AtomicU64::new(1),
            max_conns_per_node,
            max_control_frame,
            passes,
        });

        let accept_ep = ep.clone();
        let task = tokio::spawn(run_accept_loop(accept_ep, shared, shutdown_rx));

        Ok(Self {
            ep,
            node_id,
            addr_str,
            relay_url: relay_parsed,
            metrics,
            metrics_bound,
            shutdown_tx,
            task: Some(task),
            metrics_task,
            web_blobs_task,
            web_blobs_bound,
            certs_task,
            r2_backend,
        })
    }

    pub fn node_id(&self) -> [u8; 32] {
        self.node_id
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.ep.id()
    }

    /// Printable keeper address (`<node id>@<relay>` or `<node id>@127.0.0.1:<port>`).
    pub fn addr_str(&self) -> &str {
        &self.addr_str
    }

    /// Bound local UDP port (IPv4 preferred).
    pub fn bound_udp_port(&self) -> Option<u16> {
        first_udp_port(&self.ep)
    }

    /// Direct `EndpointAddr` suitable for connecting in tests or on localhost.
    pub fn endpoint_addr(&self) -> EndpointAddr {
        let mut addr = EndpointAddr::new(self.ep.id());
        if let Some(port) = first_udp_port(&self.ep) {
            addr = addr.with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        }
        if let Some(relay) = &self.relay_url {
            addr = addr.with_relay_url(relay.clone());
        }
        addr
    }

    pub fn metrics(&self) -> Arc<Metrics> {
        Arc::clone(&self.metrics)
    }

    pub fn metrics_addr(&self) -> Option<SocketAddr> {
        self.metrics_bound
    }

    pub fn web_blobs_addr(&self) -> Option<SocketAddr> {
        self.web_blobs_bound
    }

    /// Gracefully stop accepting connections, close the endpoint, and join server tasks.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        self.ep.close().await;
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        if let Some(task) = self.metrics_task.take() {
            let _ = task.await;
        }
        if let Some(task) = self.web_blobs_task.take() {
            let _ = task.await;
        }
        if let Some(task) = self.certs_task.take() {
            let _ = task.await;
        }
        if let Some(r2) = self.r2_backend.take() {
            let _ = tokio::task::spawn_blocking(move || r2.shutdown()).await;
        }
    }
}

impl Drop for KeeperServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(task) = self.metrics_task.take() {
            task.abort();
        }
        if let Some(task) = self.web_blobs_task.take() {
            task.abort();
        }
        if let Some(task) = self.certs_task.take() {
            task.abort();
        }
        let ep = self.ep.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                ep.close().await;
            });
        }
    }
}

/// Load a 32-byte Ed25519 key from `path`, or create a new one with mode `0600`.
pub fn load_or_create_key(path: &Path) -> Result<SecretKey> {
    if path.exists() {
        let bytes = fs::read(path).with_context(|| format!("reading key {}", path.display()))?;
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("key file {} must be 32 bytes, got {}", path.display(), bytes.len()))?;
        return Ok(SecretKey::from_bytes(&arr));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let key = SecretKey::generate();
    write_key_file(path, &key.to_bytes())?;
    Ok(key)
}

#[cfg(unix)]
fn write_key_file(path: &Path, bytes: &[u8; 32]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating key {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_key_file(path: &Path, bytes: &[u8; 32]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("creating key {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Bind an iroh endpoint accepting only `e18keep/1` (matches `ref_sync::bind_endpoint`).
pub async fn bind_endpoint(
    relay_url: Option<&str>,
    bind_udp: Option<u16>,
    key: SecretKey,
) -> Result<Endpoint> {
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(3))
        .max_idle_timeout(Some(Duration::from_secs(12).try_into()?))
        // As in ref-sync's `transport_config`: steady speed for many small files.
        .congestion_controller_factory(Arc::new(noq_proto::congestion::Bbr3Config::default()))
        .build();
    let mut builder = match relay_url {
        None => Endpoint::builder(presets::Minimal),
        Some("n0") | Some("default") => Endpoint::builder(presets::N0),
        Some(url) => {
            let url: RelayUrl = url.parse().map_err(|e| anyhow!("bad relay url {url}: {e}"))?;
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::custom([url]))
        }
    };
    if let Some(port) = bind_udp {
        builder = builder
            .bind_addr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
            .map_err(|e| anyhow!("binding UDP port {port}: {e}"))?;
    }
    let ep = builder
        .secret_key(key)
        .alpns(vec![ALPN_KEEP.to_vec()])
        .transport_config(transport)
        .bind()
        .await?;
    if let Some(relay) = relay_url
        && tokio::time::timeout(Duration::from_secs(8), ep.online()).await.is_err()
    {
        ep.close().await;
        bail!("Could not connect to relay {relay}. Check the URL and network connection.");
    }
    Ok(ep)
}

async fn run_accept_loop(ep: Endpoint, shared: Arc<SharedState>, mut shutdown: watch::Receiver<bool>) {
    let mut purge_tick = tokio::time::interval(PURGE_INTERVAL);
    purge_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    purge_tick.tick().await;
    let mut device_tick = tokio::time::interval(DEVICE_TICK);
    device_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut flush_tick = tokio::time::interval(FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    flush_tick.tick().await;

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = purge_tick.tick() => {
                let s = Arc::clone(&shared);
                let _ = tokio::task::spawn_blocking(move || {
                    let mut k = s.keeper.lock().expect("keeper mutex poisoned");
                    let _ = k.purge_expired(now_ms());
                }).await;
            }
            _ = device_tick.tick() => {
                let s = Arc::clone(&shared);
                let planned = tokio::task::spawn_blocking(move || {
                    let mut k = s.keeper.lock().expect("keeper mutex poisoned");
                    let now = now_ms();
                    let out = k.expire_device_requests(now);
                    plan_deliveries(&mut k, &s.metrics, [0; 32], None, false, out, now)
                }).await;
                if let Ok(planned) = planned && !planned.is_empty() {
                    let mut stalled = Vec::new();
                    {
                        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
                        for item in planned {
                            if let DeliveryTarget::Account { account, except } = item.target {
                                send_to_account_in_hub(&mut hub, &account, &except, &item.encoded, &mut stalled);
                            }
                        }
                    }
                    for conn in stalled {
                        conn.close(VarInt::from_u32(REASON_BUSY as u32), b"slow reader");
                    }
                }
            }
            _ = flush_tick.tick() => {
                flush_keeper(&shared).await;
            }
            incoming = ep.accept() => {
                let Some(incoming) = incoming else {
                    break;
                };
                let s = Arc::clone(&shared);
                let rx = shutdown.clone();
                tokio::spawn(async move {
                    accept_and_serve(incoming, s, rx).await;
                });
            }
        }
    }

    // Close all active client connections on shutdown.
    let active: Vec<Connection> = {
        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
        let conns = hub.conns.values().map(|c| c.conn.clone()).collect();
        hub.conns.clear();
        hub.node_conns.clear();
        conns
    };
    for conn in active {
        conn.close(VarInt::from_u32(0), b"shutdown");
    }
    flush_keeper(&shared).await;
}

async fn flush_keeper(shared: &Arc<SharedState>) {
    let s = Arc::clone(shared);
    let _ = tokio::task::spawn_blocking(move || {
        let mut k = s.keeper.lock().expect("keeper mutex poisoned");
        if let Err(e) = k.flush() {
            eprintln!("miref-keeper: flushing counters failed: {e:#}");
        }
    })
    .await;
}

async fn accept_and_serve(incoming: Incoming, shared: Arc<SharedState>, shutdown: watch::Receiver<bool>) {
    let Ok(connecting) = incoming.accept() else {
        return;
    };
    let Ok(Ok(conn)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, connecting).await else {
        return;
    };

    let peer_node = *conn.remote_id().as_bytes();

    // Banned nodes are dropped before any stream is read.
    let s = Arc::clone(&shared);
    let (banned, evictions) = tokio::task::spawn_blocking(move || {
        let mut k = s.keeper.lock().expect("keeper mutex poisoned");
        let evictions = maybe_reload_bans_locked(&s, &mut k);
        (k.bans().is_node_banned(&peer_node), evictions)
    })
    .await
    .unwrap_or((true, None));
    if let Some((boards, nodes)) = evictions {
        prune_banned_hub_memberships(&shared, &boards, &nodes);
    }
    if banned {
        shared.metrics.inc_refusal(REASON_BANNED);
        conn.close(VarInt::from_u32(REASON_BANNED as u32), b"banned");
        return;
    }

    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(CONN_OUTBOX_CAP);

    let conn_id = {
        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
        let current = hub.node_conns.get(&peer_node).map_or(0, Vec::len);
        if current >= shared.max_conns_per_node {
            shared.metrics.inc_refusal(REASON_BUSY);
            eprintln!(
                "miref-keeper: refused conn from {} (limit {})",
                short_id(&peer_node),
                shared.max_conns_per_node
            );
            conn.close(VarInt::from_u32(REASON_BUSY as u32), b"too many connections");
            return;
        }
        let id = shared.next_conn_id.fetch_add(1, Ordering::Relaxed);
        hub.conns.insert(
            id,
            ConnHandle {
                node: peer_node,
                account: None,
                device_cap: false,
                tx: out_tx.clone(),
                boards: HashSet::new(),
                conn: conn.clone(),
            },
        );
        hub.node_conns.entry(peer_node).or_default().push(id);
        shared.metrics.inc_connection_accepted();
        id
    };

    let dropped_boards = serve_connection(
        conn_id,
        peer_node,
        conn.clone(),
        out_tx,
        out_rx,
        Arc::clone(&shared),
        shutdown,
    )
    .await;

    cleanup_connection(peer_node, dropped_boards, &shared).await;
}

async fn serve_connection(
    conn_id: u64,
    peer_node: [u8; 32],
    conn: Connection,
    out_tx: mpsc::Sender<Vec<u8>>,
    mut out_rx: mpsc::Receiver<Vec<u8>>,
    shared: Arc<SharedState>,
    mut shutdown: watch::Receiver<bool>,
) -> HashSet<[u8; 16]> {
    let (writer_err_tx, mut writer_err_rx) = oneshot::channel::<()>();
    let writer_conn = conn.clone();
    let writer_task = tokio::spawn(async move {
        let Ok(mut s_out) = writer_conn.open_uni().await else {
            let _ = writer_err_tx.send(());
            return;
        };
        while let Some(frame) = out_rx.recv().await {
            if write_raw(&mut s_out, &frame).await.is_err() {
                let _ = writer_err_tx.send(());
                return;
            }
        }
        let _ = s_out.finish();
        let _ = tokio::time::timeout(Duration::from_millis(500), s_out.stopped()).await;
    });

    let blob_conn = conn.clone();
    let blob_shared = Arc::clone(&shared);
    let blob_task = tokio::spawn(async move {
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_BLOBS_PER_CONN));
        while let Ok((send, recv)) = blob_conn.accept_bi().await {
            let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                break;
            };
            let s = Arc::clone(&blob_shared);
            tokio::spawn(async move {
                let _permit = permit;
                handle_blob_stream(conn_id, peer_node, send, recv, s).await;
            });
        }
    });

    let reader_conn = conn.clone();
    let reader_shared = Arc::clone(&shared);
    let reader_out = out_tx.clone();
    let mut reader_task = tokio::spawn(async move {
        let Ok(mut s_in) = reader_conn.accept_uni().await else {
            return;
        };
        let max_frame = reader_shared.max_control_frame;
        while let Ok(raw) = read_raw(&mut s_in, max_frame).await {
            // Skip unknown future ToKeeper variants without closing the connection (spec §7).
            let Ok(msg) = kwire::decode::<ToKeeper>(&raw) else {
                continue;
            };
            if process_control_msg(conn_id, peer_node, msg, &reader_out, &reader_shared)
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let mut clean_eof = false;
    tokio::select! {
        _ = &mut reader_task => {
            clean_eof = true;
        }
        _ = &mut writer_err_rx => {
            reader_task.abort();
        }
        _ = conn.closed() => {
            reader_task.abort();
        }
        _ = shutdown.changed() => {
            reader_task.abort();
        }
    }

    blob_task.abort();
    // Drop hub's clone of `out_tx` and our own `out_tx` so `writer_task` can drain & finish.
    let dropped_boards = detach_hub_entry(conn_id, peer_node, &shared).unwrap_or_default();
    drop(out_tx);
    if clean_eof {
        let _ = tokio::time::timeout(Duration::from_millis(500), writer_task).await;
    } else {
        writer_task.abort();
    }
    conn.close(VarInt::from_u32(0), b"bye");
    dropped_boards
}

fn detach_hub_entry(conn_id: u64, peer_node: [u8; 32], shared: &SharedState) -> Option<HashSet<[u8; 16]>> {
    let mut hub = shared.hub.lock().expect("hub mutex poisoned");
    let removed = hub.conns.remove(&conn_id)?;
    if let Some(list) = hub.node_conns.get_mut(&peer_node) {
        list.retain(|&id| id != conn_id);
        if list.is_empty() {
            hub.node_conns.remove(&peer_node);
        }
    }
    shared.metrics.dec_connection_open();
    Some(removed.boards)
}

async fn cleanup_connection(
    peer_node: [u8; 32],
    dropped_boards: HashSet<[u8; 16]>,
    shared: &Arc<SharedState>,
) {
    let remaining_boards: HashSet<[u8; 16]> = {
        let hub = shared.hub.lock().expect("hub mutex poisoned");
        let mut remaining = HashSet::new();
        if let Some(ids) = hub.node_conns.get(&peer_node) {
            for id in ids {
                if let Some(c) = hub.conns.get(id) {
                    remaining.extend(c.boards.iter().copied());
                }
            }
        }
        remaining
    };

    // Unsubscribe `peer_node` from any board no longer open on any of its connections.
    let s = Arc::clone(shared);
    let _ = tokio::task::spawn_blocking(move || {
        let mut k = s.keeper.lock().expect("keeper mutex poisoned");
        if remaining_boards.is_empty() {
            k.disconnect_node(&peer_node);
        } else {
            for keep in dropped_boards {
                if !remaining_boards.contains(&keep) {
                    k.unsubscribe_board(&keep, &peer_node);
                }
            }
        }
    })
    .await;
}

async fn run_certs_refresh_loop(verifier: Arc<AccountVerifier>, mut shutdown: watch::Receiver<bool>) {
    loop {
        let wait = if verifier.has_certs() {
            CERTS_REFRESH_INTERVAL
        } else {
            CERTS_RETRY_INTERVAL
        };
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(wait) => {
                if let Err(e) = verifier.refresh_certs().await {
                    eprintln!("miref-keeper: Google certs refresh failed: {e:#}");
                }
            }
        }
    }
}

/// How a connection says which account it is.
enum AccountClaim {
    /// A Google ID token bound to the device key.
    Token(String),
    /// The Google account id of a token this device showed before.
    Known(String),
}

async fn handle_account_msg(
    conn_id: u64,
    peer_node: [u8; 32],
    claim: AccountClaim,
    caller_out: &mpsc::Sender<Vec<u8>>,
    shared: &Arc<SharedState>,
) -> Result<()> {
    // Check bans and per-node rate limit before doing RSA work.
    let s = Arc::clone(shared);
    let (banned, allowed, evictions) = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        let evictions = maybe_reload_bans_locked(&s, &mut keeper);
        let banned = keeper.bans().is_node_banned(&peer_node);
        let allowed = !banned && keeper.check_rate_limit(peer_node, now);
        (banned, allowed, evictions)
    })
    .await?;

    if let Some((boards, nodes)) = evictions {
        prune_banned_hub_memberships(shared, &boards, &nodes);
    }

    let mut device_frames: Option<[u8; 16]> = None;
    let resp = if banned {
        shared.metrics.inc_refusal(REASON_BANNED);
        FromKeeper::Account { ok: false, why: REASON_BANNED }
    } else if !allowed {
        shared.metrics.inc_refusal(REASON_RATE_LIMITED);
        FromKeeper::Account { ok: false, why: REASON_RATE_LIMITED }
    } else if let Some(verifier) = &shared.account_verifier {
        let s = Arc::clone(shared);
        let res = match claim {
            AccountClaim::Token(token) => {
                let v = Arc::clone(verifier);
                let now_secs = (now_ms() / 1000) as i64;
                let (mut res, token) = tokio::task::spawn_blocking(move || {
                    let r = v.verify(&token, &peer_node, now_secs);
                    (r, token)
                })
                .await?;
                if res == Err(VerifyError::UnknownKey) && verifier.try_claim_miss_refresh() {
                    if verifier.refresh_certs().await.is_ok() {
                        let v = Arc::clone(verifier);
                        let now_secs = (now_ms() / 1000) as i64;
                        res = tokio::task::spawn_blocking(move || v.verify(&token, &peer_node, now_secs))
                            .await?;
                    } else {
                        drop(token);
                    }
                } else {
                    drop(token);
                }
                if let Ok(acct) = res {
                    let saved = tokio::task::spawn_blocking(move || {
                        let root = s.keeper.lock().expect("keeper mutex poisoned").root().to_owned();
                        crate::devices::remember(&root, &peer_node, acct, now_ms())
                    })
                    .await?;
                    if let Err(e) = saved {
                        // The device shows a token again next time.
                        eprintln!("miref-keeper: cannot remember a device: {e:#}");
                    }
                }
                res
            }
            AccountClaim::Known(sub) => {
                let acct = verifier.account_of(&sub);
                tokio::task::spawn_blocking(move || {
                    let root = s.keeper.lock().expect("keeper mutex poisoned").root().to_owned();
                    let Some(acct) = acct else {
                        crate::devices::forget(&root, &peer_node);
                        return Err(VerifyError::MissingSubject);
                    };
                    crate::devices::resume(&root, &peer_node, acct, now_ms()).then_some(acct).ok_or(VerifyError::TooOld)
                })
                .await?
            }
        };

        match res {
            Ok(acct) => {
                let open_boards: Vec<[u8; 16]> = {
                    let mut hub = shared.hub.lock().expect("hub mutex poisoned");
                    match hub.conns.get_mut(&conn_id) {
                        Some(c) => {
                            c.account = Some(acct);
                            c.boards.iter().copied().collect()
                        }
                        None => Vec::new(),
                    }
                };
                // Boards opened before the token came (the order clients use) are bound now.
                if !open_boards.is_empty() {
                    let s = Arc::clone(shared);
                    tokio::task::spawn_blocking(move || {
                        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
                        keeper.bind_account_on_boards(peer_node, &open_boards, acct);
                    })
                    .await?;
                }
                device_frames = Some(acct);
                FromKeeper::Account { ok: true, why: REASON_OK }
            }
            Err(_) => {
                let mut hub = shared.hub.lock().expect("hub mutex poisoned");
                if let Some(c) = hub.conns.get_mut(&conn_id) {
                    c.account = None;
                }
                shared.metrics.inc_refusal(REASON_SIGN_IN_NEEDED);
                FromKeeper::Account { ok: false, why: REASON_SIGN_IN_NEEDED }
            }
        }
    } else {
        FromKeeper::Account { ok: false, why: REASON_NOT_ALLOWED }
    };

    // Any refusal leaves the connection without an account, as the client assumes: a device switching accounts
    // while banned or rate limited must not go on as the old one (review devsync-w1 #4).
    if matches!(resp, FromKeeper::Account { ok: false, .. }) {
        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
        if let Some(c) = hub.conns.get_mut(&conn_id) {
            c.account = None;
        }
    }
    let ended = end_lost_account_sessions(conn_id, peer_node, shared).await?;
    // Open add-device requests (and an answer that came while away) go to a device that can read them.
    let mut device_msgs = Vec::new();
    if let Some(acct) = device_frames
        && shared.hub.lock().expect("hub mutex poisoned").conns.get(&conn_id).is_some_and(|c| c.device_cap)
    {
        let s = Arc::clone(shared);
        device_msgs = tokio::task::spawn_blocking(move || {
            let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
            keeper.device_account_verified(acct, peer_node, now_ms())
        })
        .await?;
    }
    for msg in std::iter::once(resp).chain(ended).chain(device_msgs.into_iter().map(|(_, m)| m)) {
        caller_out.send(kwire::encode(&msg)?).await.map_err(|_| anyhow!("caller outbox closed"))?;
    }
    Ok(())
}

/// After the account of a connection changed: close the boards it had open only through the account entry of
/// another account, so no later push reaches it. Returns the refusals to send.
async fn end_lost_account_sessions(
    conn_id: u64,
    peer_node: [u8; 32],
    shared: &Arc<SharedState>,
) -> Result<Vec<FromKeeper>> {
    let (account, open): (_, Vec<[u8; 16]>) = {
        let hub = shared.hub.lock().expect("hub mutex poisoned");
        let Some(c) = hub.conns.get(&conn_id) else {
            return Ok(Vec::new());
        };
        (c.account, c.boards.iter().copied().collect())
    };
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let s = Arc::clone(shared);
    let lost = tokio::task::spawn_blocking(move || {
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        keeper.account_changed(&peer_node, &open, account, now_ms())
    })
    .await?;
    if lost.is_empty() {
        return Ok(Vec::new());
    }
    {
        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
        if let Some(c) = hub.conns.get_mut(&conn_id) {
            c.boards.retain(|keep| !lost.contains(keep));
        }
    }
    // Keeps the session when another connection of this device still has the board open.
    cleanup_connection(peer_node, lost.iter().copied().collect(), shared).await;
    Ok(lost.into_iter().map(|keep| FromKeeper::Refused { keep, why: REASON_NOT_ALLOWED }).collect())
}

async fn process_control_msg(
    conn_id: u64,
    peer_node: [u8; 32],
    msg: ToKeeper,
    caller_out: &mpsc::Sender<Vec<u8>>,
    shared: &Arc<SharedState>,
) -> Result<()> {
    let msg = match msg {
        ToKeeper::Account { token } => {
            return handle_account_msg(conn_id, peer_node, AccountClaim::Token(token), caller_out, shared).await;
        }
        ToKeeper::AccountResume { sub } => {
            return handle_account_msg(conn_id, peer_node, AccountClaim::Known(sub), caller_out, shared).await;
        }
        msg => msg,
    };

    if let ToKeeper::Hello { caps, .. } = &msg {
        let cap = caps.contains(&ref_keep::cap_device_add());
        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
        if let Some(c) = hub.conns.get_mut(&conn_id) {
            c.device_cap = cap;
        }
    }
    // The key register and the relay are for connections that said they know them.
    if let Some(refusal) = refuse_without_device_cap(conn_id, &msg, shared) {
        shared.metrics.inc_refusal(REASON_NOT_ALLOWED);
        caller_out.send(kwire::encode(&refusal)?).await.map_err(|_| anyhow!("caller outbox closed"))?;
        return Ok(());
    }
    match &msg {
        ToKeeper::KeyReg { .. } => shared.metrics.inc_key_reg(),
        ToKeeper::DeviceAsk { req, .. } if !req.is_empty() => shared.metrics.inc_device_ask(),
        ToKeeper::DeviceAnswer { .. } => shared.metrics.inc_device_answer(),
        _ => {}
    }

    let closed_keep = match &msg {
        ToKeeper::Close { keep } => Some(*keep),
        _ => None,
    };

    // If this is a Close on a node with multiple connections, only forward Close to Keeper
    // when no other connection of `peer_node` still holds `keep` open.
    if let Some(keep) = closed_keep {
        let still_open_elsewhere = {
            let mut hub = shared.hub.lock().expect("hub mutex poisoned");
            if let Some(c) = hub.conns.get_mut(&conn_id) {
                c.boards.remove(&keep);
            }
            hub.node_conns
                .get(&peer_node)
                .map(|ids| {
                    ids.iter()
                        .any(|&id| id != conn_id && hub.conns.get(&id).is_some_and(|c| c.boards.contains(&keep)))
                })
                .unwrap_or(false)
        };
        if still_open_elsewhere {
            return Ok(());
        }
    }

    // Requests that need an open board must come on a connection that opened it
    // (another connection of the same node does not count).
    if let Some(refusal) = refuse_unless_open_here(conn_id, &msg, shared) {
        let encoded = kwire::encode(&refusal)?;
        if let FromKeeper::Refused { why, .. } | FromKeeper::Nack { why, .. } | FromKeeper::CardAck { why, .. } = refusal {
            shared.metrics.inc_refusal(why);
        }
        caller_out.send(encoded).await.map_err(|_| anyhow!("caller outbox closed"))?;
        return Ok(());
    }

    let is_append = matches!(msg, ToKeeper::Append { .. });
    let req_keep = to_keeper_keep(&msg);
    let account = conn_account(shared, conn_id);
    let s = Arc::clone(shared);

    let (deliveries, banned_evictions) = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        let banned_evictions = maybe_reload_bans_locked(&s, &mut keeper);
        let caller = Caller { node: peer_node, link: None, account };
        let responses = keeper.handle(caller, msg, now);
        let deliveries = plan_deliveries(&mut keeper, &s.metrics, peer_node, req_keep, is_append, responses, now);
        (deliveries, banned_evictions)
    })
    .await?;

    if let Some((boards, nodes)) = banned_evictions {
        prune_banned_hub_memberships(shared, &boards, &nodes);
    }

    dispatch_deliveries(conn_id, peer_node, caller_out, deliveries, shared).await
}

fn refuse_without_device_cap(conn_id: u64, msg: &ToKeeper, shared: &SharedState) -> Option<FromKeeper> {
    let refusal = match msg {
        ToKeeper::KeyReg { .. } => FromKeeper::KeyReg { why: REASON_NOT_ALLOWED, r#gen: 0, kid: [0; 8] },
        ToKeeper::DeviceAsk { id, .. } | ToKeeper::DeviceAnswer { id, .. } => {
            FromKeeper::DeviceAck { id: *id, why: REASON_NOT_ALLOWED, left_ms: 0 }
        }
        _ => return None,
    };
    let hub = shared.hub.lock().expect("hub mutex poisoned");
    (!hub.conns.get(&conn_id).is_some_and(|c| c.device_cap)).then_some(refusal)
}

fn conn_account(shared: &SharedState, conn_id: u64) -> Option<[u8; 16]> {
    let hub = shared.hub.lock().expect("hub mutex poisoned");
    hub.conns.get(&conn_id).and_then(|c| c.account)
}

fn conn_has_open(shared: &SharedState, conn_id: u64, keep: &[u8; 16]) -> bool {
    let hub = shared.hub.lock().expect("hub mutex poisoned");
    hub.conns.get(&conn_id).is_some_and(|c| c.boards.contains(keep))
}

fn refuse_unless_open_here(conn_id: u64, msg: &ToKeeper, shared: &SharedState) -> Option<FromKeeper> {
    let (keep, tag) = match msg {
        ToKeeper::Append { keep, tag, .. } | ToKeeper::Compact { keep, tag, .. } => (*keep, Some(*tag)),
        ToKeeper::Blobs { keep } | ToKeeper::CardPut { keep, .. } | ToKeeper::CardGet { keep } => (*keep, None),
        _ => return None,
    };
    if conn_has_open(shared, conn_id, &keep) {
        return None;
    }
    if matches!(msg, ToKeeper::CardPut { .. } | ToKeeper::CardGet { .. }) {
        return Some(FromKeeper::CardAck { keep, why: REASON_NOT_ALLOWED, rev: 0 });
    }
    Some(match tag {
        Some(tag) => FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED },
        None => FromKeeper::Refused { keep, why: REASON_NOT_ALLOWED },
    })
}

/// Replies that do not use up the monthly traffic budget: refusals and handshake/chain-walk
/// answers that need no Open, so an unauthenticated peer cannot spend it.
fn is_free_reply(resp: &FromKeeper) -> bool {
    matches!(
        resp,
        FromKeeper::Refused { .. }
            | FromKeeper::Nack { .. }
            | FromKeeper::Hello { .. }
            | FromKeeper::Account { .. }
            | FromKeeper::Heads { .. }
            | FromKeeper::CardAck { .. }
            | FromKeeper::KeyReg { .. }
            | FromKeeper::DeviceAck { .. }
            | FromKeeper::DeviceAsk { .. }
            | FromKeeper::DeviceAnswer { .. }
            | FromKeeper::DeviceGone { .. }
    )
}

fn plan_deliveries(
    keeper: &mut Keeper,
    metrics: &Metrics,
    caller_node: [u8; 32],
    req_keep: Option<[u8; 16]>,
    is_append: bool,
    responses: Vec<(Target, FromKeeper)>,
    now: u64,
) -> Vec<PlannedDelivery> {
    let mut planned = Vec::with_capacity(responses.len());
    let mut board_bytes: HashMap<[u8; 16], u64> = HashMap::new();
    let mut global_bytes: u64 = 0;

    for (target, resp) in responses {
        match &resp {
            FromKeeper::Ack { .. } if is_append => metrics.inc_append(),
            FromKeeper::CardAck { why: REASON_OK, .. } => {}
            FromKeeper::Refused { why, .. } | FromKeeper::Nack { why, .. } | FromKeeper::CardAck { why, .. } => {
                metrics.inc_refusal(*why);
            }
            _ => {}
        }

        let keep = from_keeper_keep(&resp).or(req_keep);
        let is_opened = matches!(resp, FromKeeper::Opened { .. });
        let is_refused = matches!(
            resp,
            FromKeeper::Refused { .. }
                | FromKeeper::Nack {
                    why: REASON_LINK_EXPIRED | REASON_TURNED_OFF | REASON_BANNED,
                    ..
                }
        );

        let Ok(encoded) = kwire::encode(&resp) else {
            continue;
        };
        let wire_bytes = if is_free_reply(&resp) { 0 } else { (4 + encoded.len()) as u64 };

        let resolved = match target {
            Target::Caller => {
                add_traffic(&mut board_bytes, &mut global_bytes, keep, wire_bytes);
                DeliveryTarget::Caller
            }
            Target::Node(node) => {
                add_traffic(&mut board_bytes, &mut global_bytes, keep, wire_bytes);
                DeliveryTarget::Node(node)
            }
            Target::Account { account, except } => DeliveryTarget::Account { account, except },
            Target::Others => {
                let subs: Vec<[u8; 32]> = keep
                    .map(|k| {
                        keeper
                            .active_subscribers(&k, now)
                            .into_iter()
                            .filter(|n| n != &caller_node)
                            .collect()
                    })
                    .unwrap_or_default();
                // Kept even when empty: the caller node's other connections may listen.
                add_traffic(
                    &mut board_bytes,
                    &mut global_bytes,
                    keep,
                    wire_bytes.saturating_mul(subs.len() as u64),
                );
                DeliveryTarget::Subscribers(subs)
            }
        };

        planned.push(PlannedDelivery {
            target: resolved,
            keep,
            is_opened,
            is_refused,
            encoded,
        });
    }

    for (keep, bytes) in board_bytes {
        if bytes > 0 {
            let _ = keeper.record_board_traffic(&keep, bytes, now);
        }
    }
    if global_bytes > 0 {
        let _ = keeper.record_traffic(global_bytes, now);
    }

    planned
}

fn add_traffic(
    board_bytes: &mut HashMap<[u8; 16], u64>,
    global_bytes: &mut u64,
    keep: Option<[u8; 16]>,
    bytes: u64,
) {
    match keep {
        Some(k) => {
            *board_bytes.entry(k).or_insert(0) += bytes;
        }
        None => {
            *global_bytes = global_bytes.saturating_add(bytes);
        }
    }
}

async fn dispatch_deliveries(
    conn_id: u64,
    caller_node: [u8; 32],
    caller_out: &mpsc::Sender<Vec<u8>>,
    deliveries: Vec<PlannedDelivery>,
    shared: &SharedState,
) -> Result<()> {
    let mut caller_frames = Vec::new();
    let mut stalled_conns = Vec::new();

    {
        let mut hub = shared.hub.lock().expect("hub mutex poisoned");
        for item in deliveries {
            match item.target {
                DeliveryTarget::Caller => {
                    if let Some(keep) = item.keep
                        && let Some(c) = hub.conns.get_mut(&conn_id)
                    {
                        if item.is_opened {
                            c.boards.insert(keep);
                        } else if item.is_refused {
                            c.boards.remove(&keep);
                        }
                    }
                    caller_frames.push(item.encoded);
                }
                DeliveryTarget::Node(node) => {
                    send_to_node_in_hub(
                        &mut hub,
                        &node,
                        item.keep,
                        item.is_refused,
                        &item.encoded,
                        &mut stalled_conns,
                    );
                }
                DeliveryTarget::Account { account, except } => {
                    send_to_account_in_hub(&mut hub, &account, &except, &item.encoded, &mut stalled_conns);
                }
                DeliveryTarget::Subscribers(nodes) => {
                    send_to_listeners(&mut hub, &nodes, caller_node, conn_id, item.keep, &item.encoded, &mut stalled_conns);
                }
            }
        }
    }

    for conn in stalled_conns {
        conn.close(VarInt::from_u32(REASON_BUSY as u32), b"slow reader");
    }

    for frame in caller_frames {
        caller_out.send(frame).await.map_err(|_| anyhow!("caller outbox closed"))?;
    }
    Ok(())
}

/// Push to the other subscribed nodes, and to the caller node's other connections that have
/// `keep` open (a node may hold up to 8 connections).
fn send_to_listeners(
    hub: &mut Hub,
    nodes: &[[u8; 32]],
    caller_node: [u8; 32],
    conn_id: u64,
    keep: Option<[u8; 16]>,
    encoded: &[u8],
    stalled: &mut Vec<Connection>,
) {
    for node in nodes {
        send_to_node_in_hub(hub, node, keep, false, encoded, stalled);
    }
    let Some(k) = keep else {
        return;
    };
    let ids = hub.node_conns.get(&caller_node).cloned().unwrap_or_default();
    for id in ids {
        if id == conn_id {
            continue;
        }
        if let Some(c) = hub.conns.get_mut(&id)
            && c.boards.contains(&k)
            && c.tx.try_send(encoded.to_vec()).is_err()
        {
            stalled.push(c.conn.clone());
        }
    }
}

/// Push to every connection of `account` that sent the add-device cap, except the device `except`.
fn send_to_account_in_hub(
    hub: &mut Hub,
    account: &[u8; 16],
    except: &[u8; 32],
    encoded: &[u8],
    stalled: &mut Vec<Connection>,
) {
    for c in hub.conns.values_mut() {
        if c.account == Some(*account) && c.device_cap && &c.node != except && c.tx.try_send(encoded.to_vec()).is_err() {
            stalled.push(c.conn.clone());
        }
    }
}

fn send_to_node_in_hub(
    hub: &mut Hub,
    node: &[u8; 32],
    keep: Option<[u8; 16]>,
    remove_board: bool,
    encoded: &[u8],
    stalled: &mut Vec<Connection>,
) {
    let Some(ids) = hub.node_conns.get(node).cloned() else {
        return;
    };
    let mut matched_any = false;
    for id in &ids {
        if let Some(c) = hub.conns.get_mut(id) {
            let on_board = keep.is_none_or(|k| c.boards.contains(&k));
            if !on_board {
                continue;
            }
            matched_any = true;
            if remove_board && let Some(k) = keep {
                c.boards.remove(&k);
            }
            if c.tx.try_send(encoded.to_vec()).is_err() {
                stalled.push(c.conn.clone());
            }
        }
    }
    // Fallback if a connection had not yet tracked `keep` locally.
    if !matched_any && remove_board {
        for id in ids {
            if let Some(c) = hub.conns.get_mut(&id) {
                if let Some(k) = keep {
                    c.boards.remove(&k);
                }
                if c.tx.try_send(encoded.to_vec()).is_err() {
                    stalled.push(c.conn.clone());
                }
            }
        }
    }
}

async fn handle_blob_stream(
    conn_id: u64,
    peer_node: [u8; 32],
    mut send: SendStream,
    mut recv: RecvStream,
    shared: Arc<SharedState>,
) {
    let Ok(raw) = read_raw(&mut recv, MAX_BLOB_REQ_FRAME).await else {
        return;
    };
    let Ok(req) = kwire::decode::<BlobReq>(&raw) else {
        let _ = send.reset(VarInt::from_u32(REASON_BAD_REQUEST as u32));
        return;
    };

    // Blob streams need the board open on this connection.
    let keep = match &req {
        BlobReq::Get(g) => g.keep,
        BlobReq::Put(p) => p.keep,
        BlobReq::Pass(keep) => *keep,
    };
    if !conn_has_open(&shared, conn_id, &keep) {
        shared.metrics.inc_refusal(REASON_NOT_ALLOWED);
        let resp = match &req {
            BlobReq::Get(_) => kwire::encode(&BlobGetResp::Refused { why: REASON_NOT_ALLOWED }),
            BlobReq::Put(_) => kwire::encode(&BlobPutResp::Refused { why: REASON_NOT_ALLOWED }),
            BlobReq::Pass(_) => kwire::encode(&BlobPassResp::Refused { why: REASON_NOT_ALLOWED }),
        };
        if let Ok(bytes) = resp {
            let _ = write_raw(&mut send, &bytes).await;
        }
        let _ = send.finish();
        return;
    }

    match req {
        BlobReq::Get(get) => handle_blob_get(conn_id, peer_node, get, send, shared).await,
        BlobReq::Put(put) => handle_blob_put(conn_id, peer_node, put, send, recv, shared).await,
        BlobReq::Pass(keep) => handle_blob_pass(conn_id, peer_node, keep, send, shared).await,
    }
}

/// Give a reader of `keep` a web address for its blobs. Without one the stream is reset, as an older keeper does.
async fn handle_blob_pass(conn_id: u64, peer_node: [u8; 32], keep: [u8; 16], mut send: SendStream, shared: Arc<SharedState>) {
    let Some(passes) = shared.passes.clone() else {
        let _ = send.reset(VarInt::from_u32(REASON_BAD_REQUEST as u32));
        return;
    };
    let caller = Caller { node: peer_node, link: None, account: conn_account(&shared, conn_id) };
    let s = Arc::clone(&shared);
    let Ok(resp) = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        match s.keeper.lock().expect("keeper mutex poisoned").may_read_blobs(&caller, &keep, now) {
            Ok(()) => BlobPassResp::Ok { url: passes.address(&keep, now), ttl_ms: crate::web_blobs::PASS_TTL_MS as u32 },
            Err(why) => {
                s.metrics.inc_refusal(why);
                BlobPassResp::Refused { why }
            }
        }
    }).await else { return };
    if let Ok(bytes) = kwire::encode(&resp) {
        let _ = write_raw(&mut send, &bytes).await;
    }
    let _ = send.finish();
}

async fn handle_blob_get(
    conn_id: u64,
    peer_node: [u8; 32],
    req: BlobGet,
    mut send: SendStream,
    shared: Arc<SharedState>,
) {
    let account = conn_account(&shared, conn_id);
    let s = Arc::clone(&shared);
    let (start, banned_evictions) = match tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        let evictions = maybe_reload_bans_locked(&s, &mut keeper);
        let caller = Caller { node: peer_node, link: None, account };
        let start = keeper.begin_blob_get(caller, req, now);
        if let BlobGetStart::Refused { why } = &start {
            s.metrics.inc_refusal(*why);
        }
        (start, evictions)
    })
    .await
    {
        Ok(v) => v,
        Err(_) => return,
    };

    if let Some((boards, nodes)) = banned_evictions {
        prune_banned_hub_memberships(&shared, &boards, &nodes);
    }

    let resp = start.response();
    let Ok(resp_bytes) = kwire::encode(&resp) else {
        return;
    };
    if write_raw(&mut send, &resp_bytes).await.is_err() {
        return;
    }

    let mut reader = match start {
        BlobGetStart::Ok { reader, .. } => reader,
        BlobGetStart::Missing | BlobGetStart::Refused { .. } => {
            let _ = send.finish();
            return;
        }
    };
    let mut pending_traffic = (4 + resp_bytes.len()) as u64;

    let mut buf = vec![0u8; BLOB_IO_CHUNK];
    loop {
        let read_res = tokio::task::spawn_blocking(move || {
            let n = reader.read(&mut buf);
            (reader, buf, n)
        })
        .await;
        let Ok((r, b, res)) = read_res else {
            break;
        };
        reader = r;
        buf = b;
        match res {
            Ok(0) => {
                let _ = send.finish();
                break;
            }
            Ok(n) => {
                if send.write_all(&buf[..n]).await.is_err() {
                    break;
                }
                pending_traffic = pending_traffic.saturating_add(n as u64);
                if pending_traffic >= TRAFFIC_FLUSH_CHUNK {
                    let flush = std::mem::take(&mut pending_traffic);
                    record_traffic_async(&shared, req.keep, flush).await;
                }
            }
            Err(_) => {
                let _ = send.reset(VarInt::from_u32(REASON_BAD_REQUEST as u32));
                break;
            }
        }
    }

    if pending_traffic > 0 {
        record_traffic_async(&shared, req.keep, pending_traffic).await;
    }
}

async fn handle_blob_put(
    conn_id: u64,
    peer_node: [u8; 32],
    req: BlobPut,
    mut send: SendStream,
    mut recv: RecvStream,
    shared: Arc<SharedState>,
) {
    let account = conn_account(&shared, conn_id);
    let s = Arc::clone(&shared);
    let (start, banned_evictions) = match tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        let evictions = maybe_reload_bans_locked(&s, &mut keeper);
        let caller = Caller { node: peer_node, link: None, account };
        let start = keeper.begin_blob_put(caller, req, now);
        if let BlobPutStart::Refused { why } = &start {
            s.metrics.inc_refusal(*why);
        }
        (start, evictions)
    })
    .await
    {
        Ok(v) => v,
        Err(_) => return,
    };

    if let Some((boards, nodes)) = banned_evictions {
        prune_banned_hub_memberships(&shared, &boards, &nodes);
    }

    let resp = start.response();
    let Ok(resp_bytes) = kwire::encode(&resp) else {
        return;
    };
    if write_raw(&mut send, &resp_bytes).await.is_err() {
        return;
    }

    let (offset, writer) = match start {
        BlobPutStart::Send { offset, writer } => (offset, writer),
        BlobPutStart::Have | BlobPutStart::Refused { .. } => {
            let _ = send.finish();
            return;
        }
    };

    let mut writer_opt = Some(writer);
    let mut received = offset;
    let mut buf = vec![0u8; BLOB_IO_CHUNK];
    let mut stream_err = false;
    let mut write_err = false;

    loop {
        match recv.read(&mut buf).await {
            Ok(Some(0)) => continue,
            Ok(Some(n)) => {
                received = received.saturating_add(n as u64);
                let mut w = writer_opt.take().expect("writer");
                let write_res = tokio::task::spawn_blocking(move || {
                    let r = w.write_all(&buf[..n]);
                    (w, buf, r)
                })
                .await;
                let Ok((w, b, res)) = write_res else {
                    write_err = true;
                    break;
                };
                writer_opt = Some(w);
                buf = b;
                if res.is_err() {
                    write_err = true;
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => {
                stream_err = true;
                break;
            }
        }
    }

    // Flush and drop `writer` before calling `finish_blob_put` or `abort_blob_put`.
    if let Some(mut w) = writer_opt.take() {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = w.flush();
            drop(w);
        })
        .await;
    }

    if write_err {
        let _ = recv.stop(VarInt::from_u32(REASON_BAD_REQUEST as u32));
        let _ = send.reset(VarInt::from_u32(REASON_BAD_REQUEST as u32));
        let s = Arc::clone(&shared);
        let _ = tokio::task::spawn_blocking(move || {
            let mut k = s.keeper.lock().expect("keeper mutex poisoned");
            k.abort_blob_put(req.keep, req.id, req.hash);
        })
        .await;
        shared.metrics.inc_refusal(REASON_BAD_REQUEST);
        return;
    }

    // Interrupted upload: keep the `.part` file on disk so the client can resume; its bytes
    // count toward the board's storage right away.
    if stream_err || received < req.total {
        let _ = send.reset(VarInt::from_u32(REASON_BAD_REQUEST as u32));
        let s = Arc::clone(&shared);
        let _ = tokio::task::spawn_blocking(move || {
            let mut k = s.keeper.lock().expect("keeper mutex poisoned");
            k.note_interrupted_blob_put(&req.keep);
        })
        .await;
        return;
    }

    // Complete upload: hash + fsync the part without the keeper lock, then verify quotas,
    // commit atomically, and push `FromKeeper::Blobs`.
    let blobs = Arc::clone(&shared.blobs);
    let _ = tokio::task::spawn_blocking(move || blobs.prepare_finish(&req.keep, &req.id, &req.hash)).await;
    let account = conn_account(&shared, conn_id);
    let s = Arc::clone(&shared);
    let outcome = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        let caller = Caller { node: peer_node, link: None, account };
        match keeper.finish_blob_put(caller, req.keep, req.id, req.hash, now) {
            Ok(events) => {
                let deliveries = plan_deliveries(
                    &mut keeper,
                    &s.metrics,
                    peer_node,
                    Some(req.keep),
                    false,
                    events,
                    now,
                );
                Ok(deliveries)
            }
            Err(why) => {
                s.metrics.inc_refusal(why);
                Err(why)
            }
        }
    })
    .await;

    match outcome {
        Ok(Ok(deliveries)) => {
            if !deliveries.is_empty() {
                let mut stalled = Vec::new();
                {
                    let mut hub = shared.hub.lock().expect("hub mutex poisoned");
                    for item in deliveries {
                        match item.target {
                            DeliveryTarget::Node(node) => {
                                send_to_node_in_hub(
                                    &mut hub,
                                    &node,
                                    item.keep,
                                    item.is_refused,
                                    &item.encoded,
                                    &mut stalled,
                                );
                            }
                            DeliveryTarget::Subscribers(nodes) => {
                                send_to_listeners(&mut hub, &nodes, peer_node, conn_id, item.keep, &item.encoded, &mut stalled);
                            }
                            DeliveryTarget::Account { .. } | DeliveryTarget::Caller => {}
                        }
                    }
                }
                for conn in stalled {
                    conn.close(VarInt::from_u32(REASON_BUSY as u32), b"slow reader");
                }
            }
            let _ = send.finish();
        }
        Ok(Err(why)) => {
            let _ = send.reset(VarInt::from_u32(why as u32));
        }
        Err(_) => {
            let _ = send.reset(VarInt::from_u32(REASON_BUSY as u32));
        }
    }
}

async fn record_traffic_async(shared: &Arc<SharedState>, keep: [u8; 16], bytes: u64) {
    let s = Arc::clone(shared);
    let _ = tokio::task::spawn_blocking(move || {
        let mut keeper = s.keeper.lock().expect("keeper mutex poisoned");
        let _ = keeper.record_board_traffic(&keep, bytes, now_ms());
    })
    .await;
}

fn maybe_reload_bans_locked(
    shared: &SharedState,
    keeper: &mut Keeper,
) -> Option<(Vec<[u8; 16]>, Vec<[u8; 32]>)> {
    let current = file_stamp(&shared.root.join("bans.json"));
    let mut prev = shared.bans_stamp.lock().expect("bans_stamp mutex poisoned");
    if *prev == current {
        return None;
    }
    *prev = current;
    drop(prev);
    keeper.reload_bans().ok()
}

fn prune_banned_hub_memberships(shared: &SharedState, boards: &[[u8; 16]], nodes: &[[u8; 32]]) {
    if boards.is_empty() && nodes.is_empty() {
        return;
    }
    let mut hub = shared.hub.lock().expect("hub mutex poisoned");
    for conn in hub.conns.values_mut() {
        if nodes.contains(&conn.node) {
            conn.boards.clear();
        } else {
            for keep in boards {
                conn.boards.remove(keep);
            }
        }
    }
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    Some(FileStamp { len: meta.len(), mtime: meta.modified().ok(), ino })
}

async fn write_raw(w: &mut SendStream, body: &[u8]) -> Result<()> {
    ensure!(body.len() <= MAX_KEEPER_FRAME as usize, "frame too large");
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(body).await?;
    Ok(())
}

async fn read_raw(r: &mut RecvStream, max_len: u32) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len);
    if n > max_len {
        bail!("frame too large ({n} > {max_len})");
    }
    // Grow with the bytes that actually arrive: a bare length prefix costs no memory.
    let n = n as usize;
    let mut body = Vec::with_capacity(n.min(READ_CHUNK));
    while body.len() < n {
        let start = body.len();
        body.resize(start + (n - start).min(READ_CHUNK), 0);
        r.read_exact(&mut body[start..]).await?;
    }
    Ok(body)
}

fn to_keeper_keep(msg: &ToKeeper) -> Option<[u8; 16]> {
    match msg {
        ToKeeper::Open { keep, .. }
        | ToKeeper::Close { keep }
        | ToKeeper::Put { keep, .. }
        | ToKeeper::PutV2 { keep, .. }
        | ToKeeper::Append { keep, .. }
        | ToKeeper::Compact { keep, .. }
        | ToKeeper::Heads { keep, .. }
        | ToKeeper::Blobs { keep }
        | ToKeeper::CardPut { keep, .. }
        | ToKeeper::CardGet { keep } => Some(*keep),
        ToKeeper::Hello { .. }
        | ToKeeper::Account { .. }
        | ToKeeper::AccountResume { .. }
        | ToKeeper::Mine
        | ToKeeper::KeyReg { .. }
        | ToKeeper::DeviceAsk { .. }
        | ToKeeper::DeviceAnswer { .. } => None,
    }
}

fn from_keeper_keep(msg: &FromKeeper) -> Option<[u8; 16]> {
    match msg {
        FromKeeper::Opened { keep, .. }
        | FromKeeper::Refused { keep, .. }
        | FromKeeper::Record { keep, .. }
        | FromKeeper::Entry { keep, .. }
        | FromKeeper::Heads { keep, .. }
        | FromKeeper::Blobs { keep, .. }
        | FromKeeper::Card { keep, .. } => Some(*keep),
        FromKeeper::Hello { .. }
        | FromKeeper::Ack { .. }
        | FromKeeper::Nack { .. }
        | FromKeeper::Account { .. }
        | FromKeeper::Mine { .. }
        | FromKeeper::KeyReg { .. }
        | FromKeeper::DeviceAck { .. }
        | FromKeeper::DeviceAsk { .. }
        | FromKeeper::DeviceAnswer { .. }
        | FromKeeper::DeviceGone { .. }
        // All-zero when it refuses a `Mine`.
        | FromKeeper::CardAck { .. } => None,
    }
}

fn first_udp_port(ep: &Endpoint) -> Option<u16> {
    let sockets = ep.bound_sockets();
    sockets
        .iter()
        .find(|s| s.is_ipv4())
        .or_else(|| sockets.first())
        .map(SocketAddr::port)
}

fn short_id(bytes: &[u8]) -> String {
    let n = bytes.len().min(4);
    encode_hex(&bytes[..n])
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ref_keep::entry::{KIND_SNAPSHOT, KIND_UPDATE, Payload, seal_entry};
    use ref_keep::keys::{keep_id, keep_salt, link_id_hash, link_key, seal};
    use ref_keep::record::{Acl, Head, KeeperAddr, LinkEntry, NodeEntry, SignedKeep, sign};
    use ref_keep::wire::link_proof;
    use tempfile::tempdir;

    #[test]
    fn put_v2_keep_routing_and_frame_ceiling_cover_dual_snapshots() {
        let keep = [0x42u8; 16];
        let rec = SignedKeep { head: Vec::new(), sig: [0; 64], acl: Vec::new() };
        let msg = ToKeeper::PutV2 { keep, tag: 7, record: rec, snapshot: None, comment_snapshot: None };
        assert_eq!(to_keeper_keep(&msg), Some(keep));
        let max_ctrl = Limits::default().clamped().max_control_frame();
        assert!(max_ctrl > 2 * 64 * 1024 * 1024);
        assert!(max_ctrl <= MAX_KEEPER_FRAME);
    }

    #[test]
    fn plan_deliveries_excludes_idle_expired_node_and_link_subscribers() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let t0 = 1_795_000_000_000u64;
        let exp = t0 + 1_000;
        let owner = SigningKey::from_bytes(&[1u8; 32]);
        let exp_node = SigningKey::from_bytes(&[2u8; 32]);
        let guest = SigningKey::from_bytes(&[3u8; 32]);
        let lsk = link_key("exp-push", "l", "s");
        let owner_pk = owner.verifying_key().to_bytes();
        let exp_node_pk = exp_node.verifying_key().to_bytes();
        let guest_pk = guest.verifying_key().to_bytes();
        let lpk = lsk.verifying_key().to_bytes();
        let salt = keep_salt("exp-push");
        let kid = keep_id(&salt, &owner_pk);
        let bck = [7u8; 32];

        let head = Head {
            v: 1,
            keep_id: kid,
            salt,
            founder: owner_pk,
            rev: 1,
            access_rev: 1,
            epoch: 1,
            signer: owner_pk,
            signers: vec![owner_pk],
            owners: vec![owner_pk],
            keeper: KeeperAddr { node: keeper_node, relay: "https://r.example".into() },
            acl_hash: [0u8; 32],
            off: false,
            moved: None, deleted: false,
        };
        let acl = Acl {
            nodes: vec![
                NodeEntry { key: owner_pk, write: true, comment: true, expires_ms: None, wrap: seal(&owner_pk, &kid, 1, &bck).unwrap() },
                NodeEntry { key: exp_node_pk, write: false, comment: false, expires_ms: Some(exp), wrap: seal(&exp_node_pk, &kid, 1, &bck).unwrap() },
            ],
            links: vec![LinkEntry {
                key: lpk,
                id_hash: link_id_hash(&salt, "l"),
                write: false,
                comment: false,
                expires_ms: Some(exp),
                wrap: seal(&lpk, &kid, 1, &bck).unwrap(),
            }],
            prev_keys: vec![],
            seal_vv: vec![],
            account: None,
        };
        let rec = sign(&head, &acl, &owner).unwrap();
        let snap = seal_entry(&kid, KIND_SNAPSHOT, 1, 0, &bck, &Payload { node: owner_pk, name: "o".into(), doc: b"s".to_vec() }, &owner).unwrap();

        let limits = Limits { min_disk_free_bytes: 0, ..Limits::default() };
        let keeper = Arc::new(Mutex::new(Keeper::open(dir.path(), keeper_node, limits, t0).unwrap()));
        let metrics = Metrics::new(Arc::clone(&keeper));
        let mut keeper = keeper.lock().unwrap();
        keeper.handle(Caller { node: owner_pk, link: None, account: None }, ToKeeper::Put { keep: kid, tag: 1, record: rec, snapshot: Some(snap) }, t0);
        keeper.handle(Caller { node: owner_pk, link: None, account: None }, ToKeeper::Open { keep: kid, proof: None, after: 0 }, t0);
        keeper.handle(Caller { node: exp_node_pk, link: None, account: None }, ToKeeper::Open { keep: kid, proof: None, after: 0 }, t0);
        let proof = link_proof(&lsk, &kid, &guest_pk, &keeper_node);
        keeper.handle(Caller { node: guest_pk, link: None, account: None }, ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }, t0);

        // Neither expired subscriber sends anything after `exp`; owner appends after `exp`.
        let upd = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck, &Payload { node: owner_pk, name: "o".into(), doc: b"u1".to_vec() }, &owner).unwrap();
        let responses = keeper.handle(
            Caller { node: owner_pk, link: None, account: None },
            ToKeeper::Append { keep: kid, tag: 2, entry: upd.clone() },
            exp,
        );
        let deliveries = plan_deliveries(&mut keeper, &metrics, owner_pk, Some(kid), true, responses, exp);
        let pushed_to: Vec<[u8; 32]> = deliveries
            .iter()
            .filter_map(|d| match &d.target {
                DeliveryTarget::Subscribers(nodes) => Some(nodes.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(pushed_to.is_empty(), "expired idle subscribers must not receive Target::Others: {pushed_to:?}");

        // Even if Target::Others is planned directly at `exp`, plan_deliveries filters expired subscribers.
        let direct = plan_deliveries(
            &mut keeper,
            &metrics,
            owner_pk,
            Some(kid),
            true,
            vec![(Target::Others, FromKeeper::Entry { keep: kid, seq: 1, entry: upd })],
            exp,
        );
        assert!(matches!(direct.as_slice(), [PlannedDelivery { target: DeliveryTarget::Subscribers(s), .. }] if s.is_empty()));
    }
}
