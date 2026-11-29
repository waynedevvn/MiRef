//! macOS glue for the warm activation handoff (the Windows named-pipe protocol over a Unix socket).
//!
//! LaunchServices already keeps one MiRef per bundle, but running the binary directly, `open -n`, or
//! a CLI launch with a link starts a second full process on the same `MIREF_HOME` (whose board then
//! opens read-only). Here, as on Windows, that second process hands its file/link targets — or an
//! empty *activate* batch — to the running instance and exits after the acknowledgement.
//!
//! * **Private directory**: lock and socket live in `<config root>/instance/` (or, for the socket
//!   only, `$TMPDIR/miref-<blake3 root>/` when the first path is too long for `sun_path`). Each is
//!   created `0700`, opened without following links and must be a directory owned by this user, so
//!   no other user can race a name inside it (unlink, swap for a link, connect early).
//! * **Election**: an exclusive `flock` on `instance.lock`, opened with `O_NOFOLLOW`; after locking,
//!   the locked inode must still be the one at that path. The kernel drops the lock when the owner
//!   dies, so a crashed primary never blocks the next launch.
//! * **Channel**: a stream socket `instance.sock`, created through libc as bind → chmod `0600` →
//!   listen, so nobody can connect before the mode is final. Whoever holds the lock removes a
//!   socket left behind by a dead owner before binding.
//! * **Requests** carry a random 16-byte nonce ahead of the shared payload; the primary remembers
//!   the last [`RECENT_NONCES`] it accepted, so a retry after a lost acknowledgement is answered
//!   `OK` without being queued twice.
//! * **Peers**: both ends check the other side's effective uid with `getpeereid`, so only the same
//!   local user can send or receive a payload. Messages use the shared wire format
//!   ([`crate::platform::activation::encode`]), framed by the client's write shutdown and bounded to
//!   [`MAX_PAYLOAD_BYTES`]; anything malformed is answered `ERR` and dropped.
//! * The listener runs on its own thread and only queues; the UI drains the queue on its wake
//!   signal, so the UI thread never blocks on a peer.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use crate::platform::activation::{
    PendingActivations, WarmActivation, handoff_enabled_from_process, take_pending, wake_receiver,
};
use crate::platform::activation::{
    HandoffAttempt, MAX_PAYLOAD_BYTES, RetryOutcome, RetryPlan, config_root_hash, decode, encode,
    queue, retry_handoff,
};

/// `sun_path` holds 104 bytes on macOS including the terminating NUL.
const MAX_SOCKET_PATH_BYTES: usize = 103;
/// Budget for the fast-path exchange with an already running primary.
const INSTANCE_WAIT_MS: u64 = 500;
/// Deadline for one request read / ack write on the listener side.
const SERVE_TIMEOUT_MS: u64 = 1_000;
const DIR_NAME: &str = "instance";
const SOCKET_NAME: &str = "instance.sock";
const LOCK_NAME: &str = "instance.lock";
/// Bytes of the per-request identity sent ahead of the shared payload.
const NONCE_LEN: usize = 16;
/// Accepted request nonces the primary remembers for retry deduplication.
const RECENT_NONCES: usize = 64;

/// Why the caller starts as a normal process instead of handing off.
pub enum WarmStart {
    /// The running primary acknowledged the payload; exit without opening a window.
    Forwarded,
    /// This process owns the instance; listen and drain `take_pending`.
    Primary(PrimaryGuard),
    /// Handoff is disabled (screenshot/check/gallery/dev flags) or the lock/socket was refused.
    Unavailable,
}

/// Holds the instance lock for the process lifetime and removes the socket it bound on drop.
pub struct PrimaryGuard {
    socket: Option<BoundSocket>,
    _lock: File,
}

struct BoundSocket {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl PrimaryGuard {
    /// Whether the socket listener is running. `false`: the app still runs as the instance (later
    /// launches see the lock held and retry, then open normally), but without warm handoff.
    pub fn listening(&self) -> bool {
        self.socket.is_some()
    }
}

impl Drop for PrimaryGuard {
    fn drop(&mut self) {
        // Remove only the socket this process bound; the lock (dropped after this body) still
        // keeps a successor from having bound its own in the meantime.
        if let Some(bound) = &self.socket
            && let Ok(meta) = std::fs::symlink_metadata(&bound.path)
            && meta.dev() == bound.dev
            && meta.ino() == bound.ino
        {
            let _ = std::fs::remove_file(&bound.path);
        }
    }
}

/// Lock and socket locations for one config root, each inside a private (`0700`) directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstancePaths {
    /// Private directory holding the lock (and the socket when it fits `sun_path`).
    pub dir: PathBuf,
    pub lock: PathBuf,
    /// Private directory holding the socket: `dir`, or the temp-dir fallback.
    pub socket_dir: PathBuf,
    pub socket: PathBuf,
}

/// The socket lives under the config root (so each `MIREF_HOME` has its own); when that path does
/// not fit `sun_path` it moves to a private directory in the per-user temp dir, keyed by the same
/// config-root hash Windows uses for its pipe name.
pub fn instance_paths(config_root: &Path, temp_dir: &Path) -> InstancePaths {
    let dir = config_root.join(DIR_NAME);
    let preferred = dir.join(SOCKET_NAME);
    let (socket_dir, socket) = if preferred.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
        (dir.clone(), preferred)
    } else {
        // Short names here: the fallback exists only because the path budget is tight
        // (`m-<16 hex>/s` adds 21 bytes to the temp dir, less than the old `miref-<24 hex>.sock`).
        let fallback = temp_dir.join(format!("m-{}", &config_root_hash(config_root)[..16]));
        let socket = fallback.join("s");
        (fallback, socket)
    };
    InstancePaths { lock: dir.join(LOCK_NAME), dir, socket_dir, socket }
}

/// Create `path` as a `0700` directory, or accept an existing one only when it is a real directory
/// (never a link) owned by this user; a looser mode on our own directory is tightened through the
/// open descriptor.
fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != effective_uid() {
        return Err(std::io::Error::new(ErrorKind::PermissionDenied, "instance dir not private"));
    }
    if meta.mode() & 0o077 != 0 {
        dir.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn ensure_private_dirs(paths: &InstancePaths) -> bool {
    ensure_private_dir(&paths.dir).is_ok()
        && (paths.socket_dir == paths.dir || ensure_private_dir(&paths.socket_dir).is_ok())
}

/// Accepted request nonces, oldest first, bounded to [`RECENT_NONCES`].
#[derive(Default)]
struct RecentNonces(VecDeque<[u8; NONCE_LEN]>);

impl RecentNonces {
    fn contains(&self, nonce: &[u8; NONCE_LEN]) -> bool {
        self.0.contains(nonce)
    }

    fn remember(&mut self, nonce: [u8; NONCE_LEN]) {
        if self.0.len() == RECENT_NONCES {
            self.0.pop_front();
        }
        self.0.push_back(nonce);
    }
}

/// `nonce || payload`: one frame per launch, resent unchanged on every retry.
fn frame(payload: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).ok()?;
    let mut framed = Vec::with_capacity(NONCE_LEN + payload.len());
    framed.extend_from_slice(&nonce);
    framed.extend_from_slice(payload);
    Some(framed)
}

fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

/// Effective uid of the process on the other end of a connected Unix socket.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    (rc == 0).then_some(uid)
}

fn open_lock(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .ok()
}

/// Take the instance lock without blocking; `None` while another process holds it, when the name
/// is a link, or when the locked inode is no longer the file at `path` (replaced in between).
fn try_lock(path: &Path) -> Option<File> {
    let file = open_lock(path)?;
    file.try_lock().ok()?;
    let locked = file.metadata().ok()?;
    let named = std::fs::symlink_metadata(path).ok()?;
    let same = locked.is_file() && named.dev() == locked.dev() && named.ino() == locked.ino();
    same.then_some(file)
}

fn remaining(started: Instant, budget_ms: u64) -> Option<Duration> {
    Duration::from_millis(budget_ms).checked_sub(started.elapsed()).filter(|left| !left.is_zero())
}

/// Send one payload and wait for the primary's `OK`. The whole exchange shares one deadline.
///
/// Socket timeouts are set once, right after connecting: macOS refuses `setsockopt` with `EINVAL`
/// once the peer has closed, which a fast primary does right after writing its acknowledgement —
/// re-arming the timeout before the read would turn a delivered handoff into a failed one (and the
/// retry would deliver it again).
fn forward(socket: &Path, payload: &[u8], budget_ms: u64) -> bool {
    let started = Instant::now();
    let Ok(mut stream) = UnixStream::connect(socket) else { return false };
    // Never hand a path or an invitation link to a listener another user bound.
    if peer_uid(&stream) != Some(effective_uid()) {
        return false;
    }
    let Some(left) = remaining(started, budget_ms) else { return false };
    if stream.set_write_timeout(Some(left)).is_err() || stream.set_read_timeout(Some(left)).is_err() {
        return false;
    }
    if stream.write_all(payload).is_err() || stream.shutdown(std::net::Shutdown::Write).is_err() {
        return false;
    }
    let mut ack = Vec::with_capacity(8);
    let mut chunk = [0u8; 8];
    while remaining(started, budget_ms).is_some() {
        match stream.read(&mut chunk) {
            Ok(0) => return ack == b"OK\n",
            Ok(read) if ack.len() + read <= 8 => ack.extend_from_slice(&chunk[..read]),
            Ok(_) => return false,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    false
}

/// Read one framed request (nonce + payload) up to EOF, bounded in size and in time (the per-read
/// timeout is armed once; see [`forward`]). `None` for an oversized, stalled or broken request.
fn read_request(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let started = Instant::now();
    stream.set_read_timeout(Some(Duration::from_millis(SERVE_TIMEOUT_MS))).ok()?;
    let mut payload = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        remaining(started, SERVE_TIMEOUT_MS)?;
        match stream.read(&mut chunk) {
            Ok(0) => return Some(payload),
            Ok(read) => {
                if payload.len() + read > NONCE_LEN + MAX_PAYLOAD_BYTES {
                    return None;
                }
                payload.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Answer one connection: same-user peers only, decoded batches go to `sink`. A nonce already
/// accepted is a retry whose acknowledgement got lost: answer `OK` again, queue nothing.
fn serve_one(mut stream: UnixStream, sink: fn(&[WarmActivation]) -> bool, recent: &mut RecentNonces) {
    if peer_uid(&stream) != Some(effective_uid()) {
        return;
    }
    let accepted = read_request(&mut stream).is_some_and(|framed| {
        let Some((nonce, payload)) = framed.split_first_chunk::<NONCE_LEN>() else { return false };
        if recent.contains(nonce) {
            return true;
        }
        let delivered = decode(payload).is_ok_and(|items| sink(&items));
        if delivered {
            recent.remember(*nonce);
        }
        delivered
    });
    let ack: &[u8] = if accepted { b"OK\n" } else { b"ERR\n" };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(SERVE_TIMEOUT_MS)));
    let _ = stream.write_all(ack);
}

/// Bind `path` and set its mode to `0600` *before* `listen`, so no connection can be queued while
/// the mode is still the umask's. The caller made sure the name is free inside a private dir.
fn bind_private(path: &Path) -> Option<UnixListener> {
    let bytes = path.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return None;
    }
    addr.sun_len = std::mem::size_of::<libc::sockaddr_un>() as u8;
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as libc::c_char;
    }
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return None;
    }
    let addr_ptr = (&raw const addr).cast::<libc::sockaddr>();
    let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    if unsafe { libc::bind(fd.as_raw_fd(), addr_ptr, addr_len) } != 0 {
        return None;
    }
    let ready = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_ok()
        && unsafe { libc::listen(fd.as_raw_fd(), 128) } == 0;
    if !ready {
        let _ = std::fs::remove_file(path);
        return None;
    }
    Some(UnixListener::from(fd))
}

/// Remove a socket left by a dead primary (the caller holds the lock, so no live owner exists, and
/// the private dir keeps other users from swapping the name), bind a fresh one with mode `0600`
/// and serve it on a background thread.
fn start_listener(socket: &Path, sink: fn(&[WarmActivation]) -> bool) -> Option<BoundSocket> {
    if let Ok(meta) = std::fs::symlink_metadata(socket) {
        // Only ever unlink a stale socket; a regular file or a link under that name is left alone.
        if !meta.file_type().is_socket() {
            return None;
        }
        std::fs::remove_file(socket).ok()?;
    }
    let listener = bind_private(socket)?;
    let Ok(meta) = std::fs::symlink_metadata(socket) else {
        let _ = std::fs::remove_file(socket);
        return None;
    };
    std::thread::Builder::new()
        .name("miref-activation".into())
        .spawn(move || {
            let mut recent = RecentNonces::default();
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => serve_one(stream, sink, &mut recent),
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    // Transient accept errors (EMFILE, ECONNABORTED): keep serving.
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        })
        .ok()?;
    Some(BoundSocket { path: socket.to_path_buf(), dev: meta.dev(), ino: meta.ino() })
}

fn primary(lock: File, paths: &InstancePaths, sink: fn(&[WarmActivation]) -> bool) -> WarmStart {
    let socket = start_listener(&paths.socket, sink);
    WarmStart::Primary(PrimaryGuard { socket, _lock: lock })
}

/// [`begin`] for explicit paths and queue sink (tests use a sink of their own).
fn begin_with(
    items: &[WarmActivation],
    paths: &InstancePaths,
    plan: RetryPlan,
    sink: fn(&[WarmActivation]) -> bool,
) -> WarmStart {
    if !ensure_private_dirs(paths) {
        return WarmStart::Unavailable;
    }
    let Some(payload) = encode(items).ok().and_then(|payload| frame(&payload)) else {
        return WarmStart::Unavailable;
    };
    if forward(&paths.socket, &payload, INSTANCE_WAIT_MS) {
        return WarmStart::Forwarded;
    }
    if let Some(lock) = try_lock(&paths.lock) {
        return primary(lock, paths, sink);
    }
    // Another launch holds the instance and may still be binding: retry inside a bounded window,
    // and take the lock over as soon as its owner is gone.
    let taken: std::cell::RefCell<Option<File>> = std::cell::RefCell::new(None);
    let started = Instant::now();
    let outcome = retry_handoff(
        plan,
        || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        || {
            if forward(&paths.socket, &payload, u64::from(plan.attempt_ms.max(1))) {
                HandoffAttempt::Forwarded
            } else {
                HandoffAttempt::NotReady
            }
        },
        || match try_lock(&paths.lock) {
            Some(lock) => {
                *taken.borrow_mut() = Some(lock);
                false
            }
            None => true,
        },
    );
    match outcome {
        RetryOutcome::Forwarded => WarmStart::Forwarded,
        RetryOutcome::PrimaryGone | RetryOutcome::Deadline => {
            match taken.into_inner().or_else(|| try_lock(&paths.lock)) {
                Some(lock) => primary(lock, paths, sink),
                // A live primary that never answered: run normally (its board stays read-only
                // here) rather than dropping the targets this launch was started with.
                None => WarmStart::Unavailable,
            }
        }
    }
}

/// Forward this launch's targets (or an activate request) to a running MiRef on the same config
/// root, or become the primary that listens for later launches.
pub fn begin(items: &[WarmActivation], config_root: &Path) -> WarmStart {
    if !handoff_enabled_from_process() {
        return WarmStart::Unavailable;
    }
    if std::fs::create_dir_all(config_root).is_err() {
        return WarmStart::Unavailable;
    }
    let paths = instance_paths(config_root, &std::env::temp_dir());
    begin_with(items, &paths, RetryPlan::default(), queue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Each test owns its sink slot, so the listener threads never touch the global queue that the
    /// shared activation tests drain.
    macro_rules! sink {
        ($slot:ident) => {{
            static $slot: Mutex<Vec<Vec<WarmActivation>>> = Mutex::new(Vec::new());
            fn sink(items: &[WarmActivation]) -> bool {
                $slot.lock().unwrap().push(items.to_vec());
                true
            }
            (&$slot, sink as fn(&[WarmActivation]) -> bool)
        }};
    }

    fn scratch(name: &str) -> InstancePaths {
        let dir = std::env::temp_dir().join(format!("miref-mac-act-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = instance_paths(&dir, &std::env::temp_dir());
        assert!(ensure_private_dirs(&paths));
        paths
    }

    /// One raw request on the socket; returns the acknowledgement bytes.
    fn send(socket: &Path, bytes: &[u8]) -> Vec<u8> {
        let mut stream = UnixStream::connect(socket).unwrap();
        let _ = stream.write_all(bytes);
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut ack = Vec::new();
        let _ = stream.read_to_end(&mut ack);
        ack
    }

    fn quick() -> RetryPlan {
        RetryPlan { deadline_ms: 200, interval_ms: 5, attempt_ms: 50 }
    }

    fn item(target: &str) -> WarmActivation {
        WarmActivation::new(target).unwrap()
    }

    #[test]
    fn a_second_launch_forwards_targets_and_activate_to_the_primary() {
        let (got, sink) = sink!(GOT_FORWARD);
        let paths = scratch("forward");
        let WarmStart::Primary(guard) = begin_with(&[], &paths, quick(), sink) else {
            panic!("first launch becomes the primary")
        };
        assert!(guard.listening());
        let mode = std::fs::metadata(&paths.socket).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket is user-only");
        let dir_mode = std::fs::metadata(&paths.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "lock and socket sit in a private dir");

        let batch = [item("/tmp/a.mir"), item("miref://board/x#grant")];
        assert!(matches!(begin_with(&batch, &paths, quick(), sink), WarmStart::Forwarded));
        assert!(matches!(begin_with(&[], &paths, quick(), sink), WarmStart::Forwarded));
        assert_eq!(*got.lock().unwrap(), vec![batch.to_vec(), Vec::new()]);

        drop(guard);
        assert!(!paths.socket.exists(), "the primary removes its socket on drop");
    }

    #[test]
    fn a_stale_socket_from_a_dead_primary_is_replaced() {
        let (got, sink) = sink!(GOT_STALE);
        let paths = scratch("stale");
        // A primary that died: its socket file stays, nobody listens, the lock is free.
        drop(UnixListener::bind(&paths.socket).unwrap());
        assert!(paths.socket.exists());
        let batch = [item("/tmp/stale.mir")];
        let WarmStart::Primary(guard) = begin_with(&batch, &paths, quick(), sink) else {
            panic!("a dead primary's socket must not block the next launch")
        };
        assert!(guard.listening());
        assert!(matches!(begin_with(&batch, &paths, quick(), sink), WarmStart::Forwarded));
        assert_eq!(*got.lock().unwrap(), vec![batch.to_vec()]);
    }

    #[test]
    fn a_regular_file_under_the_socket_name_is_never_unlinked() {
        let (_, sink) = sink!(GOT_FILE);
        let paths = scratch("file");
        std::fs::write(&paths.socket, b"keep").unwrap();
        let WarmStart::Primary(guard) = begin_with(&[], &paths, quick(), sink) else { panic!() };
        assert!(!guard.listening());
        assert_eq!(std::fs::read(&paths.socket).unwrap(), b"keep");
    }

    #[test]
    fn a_held_lock_without_a_listener_runs_normally_after_the_retry_window() {
        let (_, sink) = sink!(GOT_HELD);
        let paths = scratch("held");
        let _held = try_lock(&paths.lock).expect("lock");
        assert!(matches!(begin_with(&[], &paths, quick(), sink), WarmStart::Unavailable));
    }

    #[test]
    fn malformed_or_oversized_requests_get_err_and_reach_nothing() {
        let (got, sink) = sink!(GOT_BAD);
        let paths = scratch("bad");
        let WarmStart::Primary(_guard) = begin_with(&[], &paths, quick(), sink) else { panic!() };
        got.lock().unwrap().clear();
        assert_eq!(send(&paths.socket, b"garbage"), b"ERR\n");
        let unframed = encode(&[item("/tmp/x.mir")]).unwrap();
        assert_eq!(send(&paths.socket, &unframed), b"ERR\n", "a payload without nonce is malformed");
        assert_eq!(send(&paths.socket, &vec![0u8; NONCE_LEN + MAX_PAYLOAD_BYTES + 1]), b"ERR\n");
        assert!(got.lock().unwrap().is_empty());
    }

    #[test]
    fn a_retried_request_after_a_lost_ack_is_delivered_once() {
        let (got, sink) = sink!(GOT_RETRY);
        let paths = scratch("retry");
        let WarmStart::Primary(_guard) = begin_with(&[], &paths, quick(), sink) else { panic!() };
        let batch = [item("/tmp/once.mir")];
        let framed = frame(&encode(&batch).unwrap()).unwrap();
        assert_eq!(send(&paths.socket, &framed), b"OK\n");
        assert_eq!(send(&paths.socket, &framed), b"OK\n", "the retry is acknowledged again");
        // A new launch with the same targets has its own nonce and is delivered.
        assert_eq!(send(&paths.socket, &frame(&encode(&batch).unwrap()).unwrap()), b"OK\n");
        assert_eq!(*got.lock().unwrap(), vec![batch.to_vec(), batch.to_vec()]);
    }

    #[test]
    fn recent_nonces_are_bounded_and_forget_the_oldest() {
        let mut recent = RecentNonces::default();
        for n in 0..=RECENT_NONCES as u8 {
            recent.remember([n; NONCE_LEN]);
        }
        assert_eq!(recent.0.len(), RECENT_NONCES);
        assert!(!recent.contains(&[0; NONCE_LEN]));
        assert!(recent.contains(&[RECENT_NONCES as u8; NONCE_LEN]));
    }

    #[test]
    fn the_instance_dir_is_private_and_never_a_link() {
        let base = std::env::temp_dir().join(format!("miref-mac-act-{}-dir", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // An existing dir of ours with a loose mode is tightened.
        let loose = base.join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o777)).unwrap();
        ensure_private_dir(&loose).unwrap();
        assert_eq!(std::fs::metadata(&loose).unwrap().permissions().mode() & 0o777, 0o700);
        // A link in its place is refused, and its target is left as it was.
        let target = base.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn a_lock_name_that_is_a_link_is_never_followed() {
        let paths = scratch("locklink");
        let victim = paths.dir.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, &paths.lock).unwrap();
        assert!(try_lock(&paths.lock).is_none());
        let (_, sink) = sink!(GOT_LOCKLINK);
        assert!(matches!(begin_with(&[], &paths, quick(), sink), WarmStart::Unavailable));
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    }

    #[test]
    fn the_socket_moves_to_temp_when_the_config_root_is_too_long_for_sun_path() {
        let tmp = Path::new("/tmp/t");
        let short = instance_paths(Path::new("/Users/u/MiRef"), tmp);
        assert_eq!(short.socket, Path::new("/Users/u/MiRef/instance/instance.sock"));
        assert_eq!(short.socket_dir, short.dir);
        let deep = PathBuf::from(format!("/Users/u/{}", "d".repeat(120)));
        let long = instance_paths(&deep, tmp);
        assert_eq!(long.lock, deep.join("instance/instance.lock"));
        assert!(long.socket_dir.starts_with(tmp) && long.socket.starts_with(&long.socket_dir));
        // A real macOS $TMPDIR (/var/folders/xx/<id>/T/) still fits.
        let real_tmp = Path::new("/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/");
        assert!(instance_paths(&deep, real_tmp).socket.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
        assert!(long.socket.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
        // Boundary: a 59-byte temp dir (the case where the first fallback layout overflowed).
        let tmp59 = PathBuf::from(format!("/{}/", "t".repeat(57)));
        assert_eq!(tmp59.as_os_str().len(), 59);
        assert!(instance_paths(&deep, &tmp59).socket.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
        let other = instance_paths(&PathBuf::from(format!("/Users/u/{}", "e".repeat(120))), tmp);
        assert_ne!(long.socket, other.socket, "each config root keeps its own socket");
    }
}
