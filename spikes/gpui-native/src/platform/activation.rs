//! Single-instance warm activation handoff for file/link opens (Windows and macOS).
//!
//! Double-clicking a `.mir` board or a `miref://` board link starts a second process while MiRef is
//! already running. That second process must not open its own workspace: it hands the file/link to
//! the running instance over a **named pipe** and exits only after the primary acknowledges it.
//! Primary election uses a **named mutex** and both objects are scoped to
//!
//! ```text
//! <UserSID> + <blake3(canonical config root)>
//! ```
//!
//! so two Windows users, or two side-by-side installs with different `MIREF_HOME`/
//! `MIREF_SCREEN_STORE` roots, can never cross-deliver a path or a board link. The pipe is created
//! with [`PIPE_REJECT_REMOTE_CLIENTS`] (remote clients are refused by the kernel), an owner-only
//! DACL (`D:(A;;GA;;;<SID>)`), [`PIPE_FIRST_INSTANCE`] (never join a pipe another process created
//! under our name) and an owner-SID check on the handle it just created; the client checks the
//! connected pipe's owner SID before writing a single byte and opens it with
//! [`PIPE_CLIENT_QOS`], so a squatted pipe can neither read the payload nor impersonate the client.
//! Messages are bounded to [`MAX_PAYLOAD_BYTES`] (`16 KiB`) and the payload is re-validated byte by
//! byte before anything is queued for the open router. Screenshot, size-check and gallery runs
//! (`MIREF_SCREEN`, `MIREF_CHECK_SIZE`, `MIREF_GALLERY`) and dev-flag launches never become a
//! primary and never forward.
//!
//! A **plain** second launch (no file, no link) forwards an empty batch — the *activate* handoff:
//! the primary brings its window to the front and the second process exits, so one `MIREF_HOME`
//! never ends up with two full processes (one of them read-only) side by side.
//!
//! On macOS the same protocol runs over a user-only Unix-domain socket in the config root, with a
//! `flock`ed lock file as the election (see `platform/macos/activation.rs`).
//!
//! This module is the platform-neutral part shared by both: wire format, target resolution,
//! instance keys, the headless gate, the process queue and the retry loop. It has no OS imports and
//! its tests run on every host; the Win32 glue lives in `platform/windows/activation.rs`.
#![allow(dead_code)]

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use async_channel::{Receiver, Sender};

/// Hard cap for one pipe message. A primary never reads more than this plus one byte, so a hostile
/// local client cannot make the UI process buffer unbounded data.
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024;

/// Maximum number of file/link targets in one handoff (an Explorer multi-selection).
pub const MAX_ITEMS: usize = 32;

/// Maximum UTF-8 length of one target; Win32 long paths stay far below this.
pub const MAX_TARGET_BYTES: usize = 8 * 1024;

/// Targets waiting in the process queue for the open router. Bounds a same-user client that keeps
/// sending activations the UI never drains.
pub const MAX_QUEUED_ITEMS: usize = 64;

/// `FILE_FLAG_FIRST_PIPE_INSTANCE`: creating the server instance fails instead of joining a pipe of
/// the same name that another process created first. Without it a squatter's pipe would receive the
/// activations meant for the primary.
pub const PIPE_FIRST_INSTANCE: u32 = 0x0008_0000;

/// `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` for the client's `CreateFileW`: the server may
/// only *identify* the client, never impersonate it and act with its token.
pub const PIPE_CLIENT_QOS: u32 = 0x0010_0000 | 0x0001_0000;

const MAGIC: [u8; 4] = *b"MFW1";
const KIND_FILE: u8 = 0;
const KIND_LINK: u8 = 1;

/// Prefix shared by the pipe and mutex names, followed by `<SID>-<blake3 root>`.
pub const INSTANCE_NAME_PREFIX: &str = "miref-activate-";

/// A Windows file/link activation target, classified only as a hint; the open router still runs
/// [`crate::open_routing`]'s (Wave 4) grant, type and lock checks before opening anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationKind {
    /// A local path (`.mir` board, `.pur`, or any file the OS associated with MiRef).
    File,
    /// A `miref://` or `http(s)://` board link, possibly carrying a grant fragment.
    Link,
}

impl ActivationKind {
    /// Classify a target by scheme. Only a hint: a link is not trusted because of this label.
    pub fn classify(target: &str) -> Self {
        let lowered = target.to_ascii_lowercase();
        if lowered.starts_with("miref://")
            || lowered.starts_with("http://")
            || lowered.starts_with("https://")
        {
            Self::Link
        } else {
            Self::File
        }
    }

    fn wire(self) -> u8 {
        match self {
            Self::File => KIND_FILE,
            Self::Link => KIND_LINK,
        }
    }

    fn from_wire(byte: u8) -> Option<Self> {
        match byte {
            KIND_FILE => Some(Self::File),
            KIND_LINK => Some(Self::Link),
            _ => None,
        }
    }
}

/// One target handed from a secondary launch to the running instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarmActivation {
    pub target: String,
}

impl WarmActivation {
    /// A target that is safe to put on the wire (non-empty, bounded, no control characters).
    pub fn new(target: impl Into<String>) -> Option<Self> {
        let target = target.into();
        validate_target(&target).ok()?;
        Some(Self { target })
    }

    pub fn kind(&self) -> ActivationKind {
        ActivationKind::classify(&self.target)
    }

    /// Keep one positional command-line argument, dropping dev flags and blanks.
    ///
    /// The argument is **not** resolved here; [`Self::from_args_in`] does that with the launching
    /// process's working directory.
    pub fn from_arg(arg: &str) -> Option<Self> {
        Self::positional(arg).map(|target| Self { target })
    }

    /// The positional (non-flag, non-blank) spelling of one argument, validated as a target.
    fn positional(arg: &str) -> Option<String> {
        let arg = arg.trim();
        if arg.is_empty() || arg.starts_with('-') {
            return None;
        }
        validate_target(arg).ok()?;
        Some(arg.to_owned())
    }

    /// Positional arguments in order, deduplicated, resolved against `cwd` and bounded.
    ///
    /// An Explorer batch with more unique targets than [`MAX_ITEMS`], or one that cannot be sent as a
    /// single message, is an explicit [`PayloadError`]: the caller reports it and opens the targets
    /// locally. Silently truncating at [`MAX_ITEMS`] would let the primary acknowledge the head of
    /// the batch while the tail disappears with the secondary process.
    pub fn from_args_in<I>(args: I, cwd: Option<&Path>) -> Result<Vec<Self>, PayloadError>
    where
        I: IntoIterator<Item = String>,
    {
        let mut items: Vec<Self> = Vec::new();
        for arg in args {
            let Some(item) = Self::positional(&arg) else { continue };
            let target = resolve_target(&item, cwd);
            if items.iter().any(|existing| existing.target == target) {
                continue;
            }
            if items.len() == MAX_ITEMS {
                return Err(PayloadError::TooManyItems);
            }
            items.push(Self { target });
        }
        if !items.is_empty() {
            // The wire limit belongs to the same promise as the count limit: a batch that cannot be
            // sent whole fails here, before a pipe is opened or a window is created.
            encode(&items)?;
        }
        Ok(items)
    }

    /// [`Self::from_args_in`] with this process's working directory.
    pub fn from_args<I: IntoIterator<Item = String>>(args: I) -> Result<Vec<Self>, PayloadError> {
        let cwd = std::env::current_dir().ok();
        Self::from_args_in(args, cwd.as_deref())
    }
}

/// Whether `target` is already anchored in a filesystem root, in either Windows or POSIX spelling.
///
/// Both spellings are recognized on every host: the payload is produced by Windows launches, and the
/// unit tests exercise the Windows spellings on macOS/Linux.
pub fn is_absolute_target(target: &str) -> bool {
    let bytes = target.as_bytes();
    // "/x", "//server/share", "\\server\share", "\\?\C:\x" and "\x" (root of the current drive).
    if matches!(bytes.first(), Some(b'/' | b'\\')) {
        return true;
    }
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// Resolve one positional target for the wire.
///
/// A relative **file** argument is resolved against the launching process's working directory: the
/// primary runs with its own directory, so an unqualified `board.mir` from Explorer would otherwise
/// be opened relative to the wrong folder. Links (`miref://`, `http(s)://`) are absolute by scheme
/// and are sent unchanged, as is any target that is already anchored.
pub fn resolve_target(target: &str, cwd: Option<&Path>) -> String {
    if ActivationKind::classify(target) == ActivationKind::Link || is_absolute_target(target) {
        return target.to_owned();
    }
    match cwd.filter(|cwd| cwd.is_absolute()) {
        Some(cwd) => cwd.join(target).to_string_lossy().into_owned(),
        None => target.to_owned(),
    }
}

/// Whether a named-pipe object is owned by this user.
///
/// A pipe's DACL decides who may open **our** pipe; it says nothing about a pipe with the same name
/// that another local user created first (named objects are first-come, first-served). The server
/// asks this of the instance it just created and the client asks it of the server it is about to
/// write to, so a path or an invitation link never leaves the process towards a foreign pipe.
pub fn pipe_owned_by_user(owner_sid: Option<&str>, user_sid: &str) -> bool {
    owner_sid.is_some_and(|owner| owner.trim().eq_ignore_ascii_case(user_sid.trim()))
}

/// Why a warm-activation payload was rejected. Every variant fails closed: the primary answers
/// `ERR` and the caller starts a normal process (or becomes the primary) instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadError {
    Empty,
    TooManyItems,
    TargetTooLong,
    PayloadTooLarge,
    InvalidTarget,
    BadMagic,
    Truncated,
    TrailingBytes,
    UnknownKind,
    InvalidUtf8,
}

impl std::fmt::Display for PayloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Empty => "no activation targets",
            Self::TooManyItems => "too many activation targets",
            Self::TargetTooLong => "activation target is too long",
            Self::PayloadTooLarge => "activation payload exceeds 16 KiB",
            Self::InvalidTarget => "invalid activation target",
            Self::BadMagic => "not a MiRef activation payload",
            Self::Truncated => "activation payload is truncated",
            Self::TrailingBytes => "activation payload has trailing bytes",
            Self::UnknownKind => "unknown activation kind",
            Self::InvalidUtf8 => "activation target is not UTF-8",
        };
        f.write_str(text)
    }
}

impl std::error::Error for PayloadError {}

fn validate_target(target: &str) -> Result<(), PayloadError> {
    if target.is_empty() {
        return Err(PayloadError::Empty);
    }
    if target.len() > MAX_TARGET_BYTES {
        return Err(PayloadError::TargetTooLong);
    }
    if target.chars().any(|c| c.is_control()) {
        return Err(PayloadError::InvalidTarget);
    }
    Ok(())
}

/// Encode one bounded activation message: magic, item count, then `(kind, len, UTF-8 bytes)`.
///
/// A batch with no targets is the **activate** handoff: a plain second launch asks the running
/// instance to come to the front and opens nothing itself. It encodes as a count of zero.
pub fn encode(items: &[WarmActivation]) -> Result<Vec<u8>, PayloadError> {
    if items.len() > MAX_ITEMS {
        return Err(PayloadError::TooManyItems);
    }
    if items.iter().any(|item| item.target.len() > MAX_TARGET_BYTES) {
        return Err(PayloadError::TargetTooLong);
    }
    let total = items
        .iter()
        .try_fold(6usize, |total, item| total.checked_add(item.target.len() + 3))
        .ok_or(PayloadError::PayloadTooLarge)?;
    if total > MAX_PAYLOAD_BYTES {
        return Err(PayloadError::PayloadTooLarge);
    }
    let mut payload = Vec::with_capacity(total);
    payload.extend_from_slice(&MAGIC);
    payload.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for item in items {
        validate_target(&item.target)?;
        let bytes = item.target.as_bytes();
        if bytes.len() > MAX_TARGET_BYTES {
            return Err(PayloadError::TargetTooLong);
        }
        payload.push(item.kind().wire());
        payload.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        payload.extend_from_slice(bytes);
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(PayloadError::PayloadTooLarge);
        }
    }
    Ok(payload)
}

/// Decode and re-validate a message received on the pipe. The declared kind must agree with the
/// scheme classification, so a sender cannot smuggle a link through the local-file path.
///
/// A count of zero is the activate handoff and yields no targets.
pub fn decode(payload: &[u8]) -> Result<Vec<WarmActivation>, PayloadError> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(PayloadError::PayloadTooLarge);
    }
    if payload.len() < 6 || payload[..4] != MAGIC {
        return Err(PayloadError::BadMagic);
    }
    let count = u16::from_le_bytes([payload[4], payload[5]]) as usize;
    if count > MAX_ITEMS {
        return Err(PayloadError::TooManyItems);
    }
    let mut cursor = 6usize;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        let kind = ActivationKind::from_wire(*payload.get(cursor).ok_or(PayloadError::Truncated)?)
            .ok_or(PayloadError::UnknownKind)?;
        cursor += 1;
        let length_bytes = payload.get(cursor..cursor + 2).ok_or(PayloadError::Truncated)?;
        let length = u16::from_le_bytes([length_bytes[0], length_bytes[1]]) as usize;
        cursor += 2;
        let raw = payload.get(cursor..cursor + length).ok_or(PayloadError::Truncated)?;
        cursor += length;
        let target = std::str::from_utf8(raw).map_err(|_| PayloadError::InvalidUtf8)?;
        validate_target(target)?;
        if ActivationKind::classify(target) != kind {
            return Err(PayloadError::InvalidTarget);
        }
        items.push(WarmActivation { target: target.to_owned() });
    }
    if cursor != payload.len() {
        return Err(PayloadError::TrailingBytes);
    }
    Ok(items)
}

/// The headless/dev switches that disable warm activation entirely.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HandoffGate {
    pub screen: bool,
    pub check_size: bool,
    pub gallery: bool,
    /// Any `--flag` argument (screenshots, benchmarks, side-by-side data dirs).
    pub dev_args: bool,
}

impl HandoffGate {
    pub fn from_process() -> Self {
        Self {
            screen: std::env::var_os("MIREF_SCREEN").is_some(),
            check_size: std::env::var_os("MIREF_CHECK_SIZE").is_some(),
            gallery: std::env::var_os("MIREF_GALLERY").is_some(),
            dev_args: std::env::args().skip(1).any(|arg| arg.starts_with("--")),
        }
    }

    pub fn allows(self) -> bool {
        self.bypass_reason().is_none()
    }

    pub fn bypass_reason(self) -> Option<&'static str> {
        if self.screen {
            Some("MIREF_SCREEN")
        } else if self.check_size {
            Some("MIREF_CHECK_SIZE")
        } else if self.gallery {
            Some("MIREF_GALLERY")
        } else if self.dev_args {
            Some("--flag")
        } else {
            None
        }
    }
}

/// Whether this process may take part in warm activation handoff (primary or secondary).
pub fn handoff_enabled_from_process() -> bool {
    HandoffGate::from_process().allows()
}

/// Named objects scoping one primary instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceNames {
    /// `\\.\pipe\miref-activate-<SID>-<blake3 root>`.
    pub pipe: String,
    /// `Local\miref-activate-<SID>-<blake3 root>` (this session only, same user).
    pub mutex: String,
}

/// Pipe and mutex names for one user and one canonical config root.
pub fn instance_names(user_sid: &str, config_root: &Path) -> InstanceNames {
    let sid = sanitized_sid_or_hash(user_sid);
    let suffix = format!("{INSTANCE_NAME_PREFIX}{sid}-{}", config_root_hash(config_root));
    InstanceNames { pipe: format!(r"\\.\pipe\{suffix}"), mutex: format!(r"Local\{suffix}") }
}

/// Hex BLAKE3 of the normalized config root. Two launches agree only when they resolve to the same
/// directory, which is what keeps `MIREF_HOME`/`MIREF_SCREEN_STORE` installs apart.
pub fn config_root_hash(config_root: &Path) -> String {
    blake3::hash(normalize_config_root(config_root).as_bytes()).to_hex().to_string()
}

/// Canonical spelling of a config root for hashing: canonical path when it exists (resolving case,
/// symlinks and `\\?\` prefixes), otherwise a lexically absolute path. Separators are unified and
/// ASCII is lowercased because Windows paths compare case-insensitively.
pub fn normalize_config_root(config_root: &Path) -> String {
    let resolved = std::fs::canonicalize(config_root)
        .or_else(|_| std::path::absolute(config_root))
        .unwrap_or_else(|_| config_root.to_path_buf());
    normalize_path_text(&resolved.to_string_lossy())
}

fn normalize_path_text(text: &str) -> String {
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_owned(),
    };
    // Pipe/mutex names must not depend on the host separator spelling; Windows is the only
    // consumer, and normalizing `\\` to `/` keeps a verbatim and a plain path hashing alike.
    let text = text.replace('\\', "/");
    let trimmed = if text.len() > 1 { text.trim_end_matches('/') } else { text.as_str() };
    trimmed.to_ascii_lowercase()
}

/// Keep a normal SID text (`S-1-5-21-…`) for named objects; anything else becomes a stable hash so
/// a malformed SID can never inject separators into a pipe/mutex name or collide two users.
pub fn sanitized_sid_or_hash(user_sid: &str) -> String {
    let trimmed = user_sid.trim();
    let valid = trimmed.len() >= 5
        && trimmed.len() <= 96
        && trimmed.starts_with("S-")
        && trimmed.chars().filter(|&c| c == '-').count() >= 3
        && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if valid {
        return trimmed.to_ascii_lowercase();
    }
    let digest = blake3::hash(trimmed.as_bytes()).to_hex().to_string();
    format!("sid-{}", &digest[..16])
}

static PENDING: Mutex<Vec<WarmActivation>> = Mutex::new(Vec::new());
/// A plain second launch asked the running instance to come to the front; never queued as a target.
static ACTIVATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAKE: OnceLock<(Sender<()>, Receiver<()>)> = OnceLock::new();

/// Queue activations received from a secondary launch. Rejects the whole batch (so the sender gets
/// an `ERR` ack and keeps its own instance) when the bounded queue is full.
///
/// An empty batch is an activate request: nothing is queued, but the open router is woken so the
/// running window comes to the front.
pub fn queue(items: &[WarmActivation]) -> bool {
    let mut pending = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if items.is_empty() {
        ACTIVATE.store(true, std::sync::atomic::Ordering::SeqCst);
    } else {
        if pending.len() + items.len() > MAX_QUEUED_ITEMS {
            return false;
        }
        pending.extend_from_slice(items);
    }
    drop(pending);
    if let Some((sender, _)) = WAKE.get() {
        let _ = sender.try_send(());
    }
    true
}

/// What a drain of the process queue found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PendingActivations {
    /// File and link targets waiting for the open router.
    pub items: Vec<WarmActivation>,
    /// A plain second launch asked for the running window to be brought to the front.
    pub activate: bool,
}

/// Drain the queued activations. The open router calls this on the wake signal and once at startup.
pub fn take_pending() -> PendingActivations {
    let mut pending = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    PendingActivations {
        items: std::mem::take(&mut *pending),
        activate: ACTIVATE.swap(false, std::sync::atomic::Ordering::SeqCst),
    }
}

/// Wake signal fired when a secondary launch queued something. Clone per listener.
///
/// Capacity one: wakes coalesce while the UI is busy (one drain takes everything queued), so a flood
/// of plain launches can never grow memory past the bounded queue.
pub fn wake_receiver() -> Receiver<()> {
    WAKE.get_or_init(|| async_channel::bounded(1)).1.clone()
}

/// What one handoff attempt learned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffAttempt {
    /// The primary acknowledged the payload.
    Forwarded,
    /// The pipe did not answer, but the instance mutex is still held: the primary is probably still
    /// creating its listener.
    NotReady,
    /// Nothing holds the instance any more: the primary exited before it could take the payload.
    PrimaryGone,
}

/// Why the losing launch stopped retrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryOutcome {
    /// The payload was handed over.
    Forwarded,
    /// The primary disappeared first; the caller may take the instance over.
    PrimaryGone,
    /// A live primary never answered within the deadline.
    Deadline,
}

/// Bounded retry budget for a launch that lost the instance election.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPlan {
    /// Total time the secondary keeps trying.
    pub deadline_ms: u64,
    /// Pause between two attempts.
    pub interval_ms: u64,
    /// How long one attempt waits for the pipe.
    pub attempt_ms: u32,
}

impl Default for RetryPlan {
    fn default() -> Self {
        Self { deadline_ms: 2_000, interval_ms: 20, attempt_ms: 250 }
    }
}

/// Remaining budget of one handoff exchange, `None` once the deadline has passed.
///
/// The client bounds the **whole** exchange with this: waiting for the instance, connecting, writing
/// the payload and reading the acknowledgement all draw from the same deadline, so a primary that
/// accepts the connection and then stops answering cannot keep the secondary blocked.
pub fn exchange_budget(elapsed_ms: u64, deadline_ms: u32) -> Option<u32> {
    let deadline = u64::from(deadline_ms);
    if elapsed_ms >= deadline { None } else { Some((deadline - elapsed_ms) as u32) }
}

/// Retry the handoff until the payload is accepted, the primary disappears, or the deadline passes.
///
/// Two Explorer launches can both find no listener before the elected primary has created its pipe.
/// The loser must not give up at once (that would open a second workspace and swallow the files it
/// was started with), so it keeps trying for [`RetryPlan::deadline_ms`] while the instance mutex stays
/// held, and reports [`RetryOutcome::PrimaryGone`] as soon as the mutex is free again so the caller
/// can take the instance over. `elapsed_ms` is an injected monotonic clock, so the loop is unit-tested
/// without sleeping.
pub fn retry_handoff(
    plan: RetryPlan,
    mut elapsed_ms: impl FnMut() -> u64,
    mut attempt: impl FnMut() -> HandoffAttempt,
    mut primary_alive: impl FnMut() -> bool,
) -> RetryOutcome {
    loop {
        match attempt() {
            HandoffAttempt::Forwarded => return RetryOutcome::Forwarded,
            HandoffAttempt::PrimaryGone => return RetryOutcome::PrimaryGone,
            HandoffAttempt::NotReady => {}
        }
        if !primary_alive() {
            return RetryOutcome::PrimaryGone;
        }
        if elapsed_ms() >= plan.deadline_ms {
            return RetryOutcome::Deadline;
        }
        if plan.interval_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(plan.interval_ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn item(target: &str) -> WarmActivation {
        WarmActivation::new(target).expect("valid target")
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("miref-activation-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn payload_round_trips_files_and_links_in_order() {
        let items = vec![
            item(r"C:\Users\ana\Boards\board one.mir"),
            item("miref://board/board-2?peer=xyz"),
            item("https://miref.e18.us/b/board-3#t=abc"),
        ];
        let payload = encode(&items).expect("encode");
        assert_eq!(&payload[..4], b"MFW1");
        let decoded = decode(&payload).expect("decode");
        assert_eq!(decoded, items);
        assert_eq!(decoded[0].kind(), ActivationKind::File);
        assert_eq!(decoded[1].kind(), ActivationKind::Link);
        assert_eq!(decoded[2].kind(), ActivationKind::Link);

        // A UTF-8 path keeps its bytes and length.
        let unicode = vec![item(r"C:\Users\ana\Ảnh\bàn.mir")];
        assert_eq!(decode(&encode(&unicode).unwrap()).unwrap(), unicode);
    }

    #[test]
    fn payload_is_bounded_to_16_kib_and_to_the_item_caps() {
        assert_eq!(MAX_PAYLOAD_BYTES, 16 * 1024);

        // 32 items just under the per-item cap already exceed the message cap.
        let long = format!("C:\\{}.mir", "x".repeat(1024));
        let many: Vec<_> = (0..MAX_ITEMS).map(|_| item(&long)).collect();
        assert_eq!(encode(&many), Err(PayloadError::PayloadTooLarge));

        // A single over-long target is rejected before it can be put on the wire.
        let huge = format!("C:\\{}.mir", "y".repeat(MAX_TARGET_BYTES));
        assert_eq!(WarmActivation::new(huge.clone()), None);
        assert_eq!(validate_target(&huge), Err(PayloadError::TargetTooLong));

        // More than MAX_ITEMS targets is rejected outright.
        let short: Vec<_> = (0..=MAX_ITEMS).map(|i| item(&format!("C:\\{i}.mir"))).collect();
        assert_eq!(encode(&short), Err(PayloadError::TooManyItems));

        // A message that grew past the cap (count header lies) is refused on read.
        let mut inflated = encode(&vec![item("C:\\a.mir")]).unwrap();
        inflated.extend(std::iter::repeat_n(b'x', MAX_PAYLOAD_BYTES));
        assert_eq!(decode(&inflated), Err(PayloadError::PayloadTooLarge));
    }

    #[test]
    fn payload_rejects_truncation_trailing_bytes_and_foreign_magic() {
        let payload = encode(&vec![item(r"C:\a.mir"), item("miref://board/b")]).unwrap();

        for cut in [0, 3, 6, 7, payload.len() - 1] {
            assert!(decode(&payload[..cut]).is_err(), "cut at {cut}");
        }
        assert_eq!(decode(&payload[..4]), Err(PayloadError::BadMagic));

        let mut trailing = payload.clone();
        trailing.push(b'\n');
        assert_eq!(decode(&trailing), Err(PayloadError::TrailingBytes));

        let mut magic = payload.clone();
        magic[3] = b'X';
        assert_eq!(decode(&magic), Err(PayloadError::BadMagic));

        let mut kind = payload.clone();
        kind[6] = 9;
        assert_eq!(decode(&kind), Err(PayloadError::UnknownKind));

        // A zero count is the activate handoff, so leftover item bytes are the error.
        let mut zero = payload.clone();
        zero[4] = 0;
        zero[5] = 0;
        assert_eq!(decode(&zero), Err(PayloadError::TrailingBytes));
    }

    #[test]
    fn payload_rejects_control_characters_and_a_mislabelled_kind() {
        assert_eq!(WarmActivation::new(""), None);
        assert_eq!(WarmActivation::new("C:\\a\nb.mir"), None);
        assert_eq!(WarmActivation::new("C:\\a\0b.mir"), None);
        // A link labelled as a local file (or the reverse) fails closed.
        let mut link = encode(&vec![item("miref://board/a")]).unwrap();
        link[6] = KIND_FILE;
        assert_eq!(decode(&link), Err(PayloadError::InvalidTarget));
        // Invalid UTF-8 inside a declared target.
        let mut utf8 = encode(&vec![item("C:\\a.mir")]).unwrap();
        let last = utf8.len() - 1;
        utf8[last] = 0xFF;
        assert_eq!(decode(&utf8), Err(PayloadError::InvalidUtf8));
        // An empty batch is the activate handoff, not a broken message.
        assert_eq!(decode(&encode(&[]).unwrap()), Ok(Vec::new()));
    }

    #[test]
    fn miref_home_isolation_gives_each_config_root_its_own_pipe_and_mutex() {
        let root_a = scratch_dir("home-a");
        let root_b = scratch_dir("home-b");
        let sid = "S-1-5-21-1004336348-1177238915-682003330-1001";

        let a = instance_names(sid, &root_a);
        let b = instance_names(sid, &root_b);
        assert_ne!(a.pipe, b.pipe, "different MIREF_HOME roots must not share the pipe");
        assert_ne!(a.mutex, b.mutex, "different MIREF_HOME roots must not share the mutex");
        assert!(a.pipe.starts_with(r"\\.\pipe\"));
        assert!(a.mutex.starts_with(r"Local\"));

        // Same directory spelled through `.`/`sub/..`: one instance, one handoff pipe.
        std::fs::create_dir_all(root_a.join("sub")).unwrap();
        let spelled = root_a.join("sub").join("..");
        assert_eq!(config_root_hash(&root_a), config_root_hash(&spelled));
        assert_eq!(instance_names(sid, &root_a), instance_names(sid, &spelled));

        // Different SID: different named objects even in the same config root.
        let other = instance_names("S-1-5-21-1-2-3-1002", &root_a);
        assert_ne!(a.pipe, other.pipe);

        // A second config root whose name is a prefix of another stays distinct.
        std::fs::create_dir_all(root_a.join("nested")).unwrap();
        assert_ne!(config_root_hash(&root_a), config_root_hash(&root_a.join("nested")));
    }

    #[test]
    fn config_root_normalization_strips_verbatim_prefixes_and_relative_roots() {
        assert_eq!(normalize_path_text(r"\\?\C:\Users\Ana\MiRef\"), "c:/users/ana/miref");
        assert_eq!(normalize_path_text(r"\\?\UNC\server\share\MiRef"), "//server/share/miref");
        assert_eq!(normalize_path_text("/Users/Ana/MiRef/"), "/users/ana/miref");
        assert_eq!(normalize_path_text("/"), "/");

        // A config root that does not exist yet still hashes as a stable absolute path.
        let missing = std::env::temp_dir().join("miref-activation-does-not-exist");
        let normalized = normalize_config_root(&missing);
        assert!(Path::new(&normalized).is_absolute(), "{normalized}");
        assert_eq!(config_root_hash(&missing), config_root_hash(&missing));
    }

    #[test]
    fn sid_text_is_sanitized_and_malformed_sids_hash_instead_of_escaping_the_name() {
        let valid = sanitized_sid_or_hash("S-1-5-21-1-2-3-1001");
        assert_eq!(valid, "s-1-5-21-1-2-3-1001");

        for hostile in ["", "S-1-5-21)\\(A;;GA;;;", "S-1", "x".repeat(200).as_str()] {
            let sanitized = sanitized_sid_or_hash(hostile);
            assert!(sanitized.starts_with("sid-"));
            assert!(sanitized.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        }
        assert_ne!(sanitized_sid_or_hash("S-1-5-21)\\(A;;GA"), sanitized_sid_or_hash("S-1-5-21"));

        // Names are ASCII only even for a Unicode config root, and no path separator leaks in.
        let unicode_root = scratch_dir("ünïcode home");
        let names = instance_names("S-1-5-21-1-2-3-1001", &unicode_root);
        assert!(names.pipe.is_ascii(), "{}", names.pipe);
        assert!(!names.pipe[r"\\.\pipe\".len()..].contains('\\'));
        assert!(!names.mutex[r"Local\".len()..].contains('\\'));
    }

    #[test]
    fn screenshot_size_check_gallery_and_dev_flags_bypass_handoff() {
        assert!(HandoffGate::default().allows());
        assert_eq!(HandoffGate::default().bypass_reason(), None);

        let screen = HandoffGate { screen: true, ..Default::default() };
        assert!(!screen.allows());
        assert_eq!(screen.bypass_reason(), Some("MIREF_SCREEN"));

        let check = HandoffGate { check_size: true, ..Default::default() };
        assert_eq!(check.bypass_reason(), Some("MIREF_CHECK_SIZE"));

        let gallery = HandoffGate { gallery: true, ..Default::default() };
        assert_eq!(gallery.bypass_reason(), Some("MIREF_GALLERY"));

        let dev = HandoffGate { dev_args: true, ..Default::default() };
        assert_eq!(dev.bypass_reason(), Some("--flag"));

        // Every switch alone is enough; two together stay disabled.
        assert!(!HandoffGate { screen: true, gallery: true, ..Default::default() }.allows());
    }

    /// The process queue is global: tests that queue and drain it run one at a time.
    fn queue_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn queued_activations_are_bounded_and_drain_in_order() {
        let _serial = queue_test_lock();
        let _ = take_pending();
        let first = vec![item("C:\\one.mir")];
        let second = vec![item("miref://board/two")];
        assert!(queue(&first));
        assert!(queue(&second));
        let drained = take_pending();
        assert_eq!(drained.items, [first[0].clone(), second[0].clone()]);
        assert!(!drained.activate, "a target handoff is not an activate");
        let drained = take_pending();
        assert!(drained.items.is_empty() && !drained.activate);

        // A batch that would overflow the queue is rejected whole, leaving earlier items intact.
        let full: Vec<_> =
            (0..MAX_QUEUED_ITEMS).map(|i| item(&format!("C:\\{i}.mir"))).collect();
        assert!(queue(&full));
        assert!(!queue(&[item("C:\\overflow.mir")]));
        let drained = take_pending();
        assert_eq!(drained.items.len(), MAX_QUEUED_ITEMS);
        assert_eq!(drained.items.last().unwrap().target, format!("C:\\{}.mir", MAX_QUEUED_ITEMS - 1));
    }

    #[test]
    fn a_plain_second_launch_queues_an_activate_that_drains_once() {
        let _serial = queue_test_lock();
        let _ = take_pending();
        // No targets: the launch only asks the running instance to come to the front.
        assert!(queue(&[]));
        let drained = take_pending();
        assert!(drained.items.is_empty());
        assert!(drained.activate);
        // The wake is one-shot: the startup drain must not focus the window again.
        assert!(!take_pending().activate);
    }

    #[test]
    fn a_flood_of_activate_requests_coalesces_into_one_pending_wake() {
        let _serial = queue_test_lock();
        let wake = wake_receiver();
        let _ = take_pending();
        while wake.try_recv().is_ok() {}
        // Two sends: one wake is delivered, the second coalesces into it.
        assert!(queue(&[]));
        assert!(queue(&[]));
        assert!(wake.try_recv().is_ok(), "the first request wakes the UI");
        assert!(wake.try_recv().is_err(), "the second one coalesces");
        for _ in 0..10_000 {
            assert!(queue(&[]));
        }
        assert_eq!(wake.len(), 1, "a flood leaves exactly one pending wake");
        assert_eq!(wake.capacity(), Some(1));
        let _ = take_pending();
        while wake.try_recv().is_ok() {}
    }

    #[test]
    fn an_empty_batch_encodes_and_decodes_as_the_activate_handoff() {
        let payload = encode(&[]).expect("an activate batch is a valid message");
        assert_eq!(&payload[..4], &MAGIC);
        assert_eq!(u16::from_le_bytes([payload[4], payload[5]]), 0);
        assert_eq!(decode(&payload), Ok(Vec::new()));
        // A count of zero with item bytes left over is still rejected, never silently truncated.
        let mut padded = payload.clone();
        padded.extend_from_slice(&[KIND_FILE, 1, 0, b'x']);
        assert_eq!(decode(&padded), Err(PayloadError::TrailingBytes));
    }

    #[test]
    fn positional_arguments_become_deduplicated_bounded_targets() {
        let args = vec![
            "--bench".to_string(),
            String::new(),
            r"C:\a.mir".to_string(),
            "miref://board/x".to_string(),
            r"C:\a.mir".to_string(),
            "--shot".to_string(),
        ];
        let items = WarmActivation::from_args_in(args, None).expect("two targets");
        assert_eq!(
            items.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(),
            vec![r"C:\a.mir", "miref://board/x"]
        );
        assert_eq!(WarmActivation::from_arg("--flag"), None);
        assert_eq!(WarmActivation::from_arg("  "), None);
        assert_eq!(WarmActivation::from_arg("board.mir").unwrap().kind(), ActivationKind::File);
        // A launch with no positional argument is a plain launch, not an error.
        assert_eq!(WarmActivation::from_args_in(Vec::new(), None), Ok(Vec::new()));
    }

    #[test]
    fn more_targets_than_one_message_can_carry_is_an_explicit_error_not_a_truncation() {
        // 33 unique targets: an Explorer multi-selection bigger than one handoff. The caller must
        // learn about it before forwarding, instead of the primary acking 32 and exiting.
        let args: Vec<String> = (0..=MAX_ITEMS).map(|i| format!(r"C:\board-{i}.mir")).collect();
        assert_eq!(WarmActivation::from_args_in(args, None), Err(PayloadError::TooManyItems));

        // Exactly the cap still hands off.
        let args: Vec<String> = (0..MAX_ITEMS).map(|i| format!(r"C:\board-{i}.mir")).collect();
        let items = WarmActivation::from_args_in(args, None).expect("32 targets");
        assert_eq!(items.len(), MAX_ITEMS);
        assert!(encode(&items).is_ok());

        // Duplicates do not count against the cap...
        let repeated = vec![String::from(r"C:\one.mir"); MAX_ITEMS + 5];
        assert_eq!(WarmActivation::from_args_in(repeated, None).unwrap().len(), 1);

        // ...but a batch that cannot fit in one 16 KiB message fails before a pipe is opened.
        let args: Vec<String> =
            (0..MAX_ITEMS).map(|i| format!("C:\\{}x{i}.mir", "x".repeat(1024))).collect();
        assert_eq!(
            WarmActivation::from_args_in(args, None),
            Err(PayloadError::PayloadTooLarge)
        );
    }

    #[test]
    fn relative_file_arguments_resolve_against_the_launching_directory() {
        let cwd = scratch_dir("launch-cwd");
        let args = vec![
            // Relative file: the primary's own working directory is not this one.
            String::from("board.mir"),
            // Links are absolute by scheme.
            String::from("miref://board/x"),
            // Already anchored files are forwarded verbatim, in every spelling.
            String::from(r"C:\Users\ana\absolute.mir"),
            String::from("/Users/ana/absolute.mir"),
            String::from(r"\\server\share\board.mir"),
        ];
        let items = WarmActivation::from_args_in(args, Some(&cwd)).expect("targets");
        assert_eq!(items[0].target, cwd.join("board.mir").to_string_lossy());
        assert_eq!(items[1].target, "miref://board/x");
        assert_eq!(items[2].target, r"C:\Users\ana\absolute.mir");
        assert_eq!(items[3].target, "/Users/ana/absolute.mir");
        assert_eq!(items[4].target, r"\\server\share\board.mir");

        // Without a usable working directory the argument is forwarded verbatim instead of being
        // resolved against the primary's (different) directory.
        assert_eq!(resolve_target("board.mir", None), "board.mir");
        assert_eq!(resolve_target("board.mir", Some(Path::new("relative/dir"))), "board.mir");

        // Both spellings are recognized on every host, so a Windows path is never joined to a POSIX
        // working directory (or the reverse).
        assert!(is_absolute_target(r"C:\x\y.mir"));
        assert!(is_absolute_target("c:/x/y.mir"));
        assert!(is_absolute_target(r"\\server\share\y.mir"));
        assert!(is_absolute_target(r"\\?\C:\x\y.mir"));
        assert!(is_absolute_target("/x/y.mir"));
        assert!(!is_absolute_target("y.mir"));
        assert!(!is_absolute_target(r"boards\y.mir"));
        assert!(!is_absolute_target(r"C:y.mir"), "a drive-relative path is not absolute");
    }

    #[test]
    fn one_deadline_covers_the_whole_handoff_exchange() {
        // Waiting for the instance, connecting, writing and reading the ack all draw from the same
        // budget, so nothing is left once the deadline has passed.
        assert_eq!(exchange_budget(0, 250), Some(250));
        assert_eq!(exchange_budget(249, 250), Some(1));
        assert_eq!(exchange_budget(250, 250), None);
        assert_eq!(exchange_budget(9_999, 250), None);

        // The retry plan's per-attempt budget is smaller than its window, so several attempts fit
        // before the secondary gives up (the race the retry exists for).
        let plan = RetryPlan::default();
        assert!(u64::from(plan.attempt_ms) < plan.deadline_ms);
    }

    #[test]
    fn a_pipe_owned_by_another_user_is_never_written_to() {
        let ours = "S-1-5-21-1004336348-1177238915-682003330-1001";
        assert!(pipe_owned_by_user(Some(ours), ours));
        // The API's SID text is uppercase; accept any casing of the same text.
        assert!(pipe_owned_by_user(Some(&ours.to_ascii_lowercase()), ours));

        // A squatter's pipe is owned by the squatter: the client must not write a path or an
        // invitation link into it, and an unreadable owner fails closed.
        assert!(!pipe_owned_by_user(None, ours));
        assert!(!pipe_owned_by_user(Some("S-1-5-21-1-2-3-1002"), ours));
        assert!(!pipe_owned_by_user(Some(""), ours));
    }

    #[test]
    fn pipe_flags_refuse_foreign_instances_and_client_impersonation() {
        // FILE_FLAG_FIRST_PIPE_INSTANCE (0x0008_0000): CreateNamedPipeW fails instead of joining a
        // pipe another process created under our name.
        assert_eq!(PIPE_FIRST_INSTANCE, 0x0008_0000);
        // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION: the server may identify the client but
        // never impersonate it (SECURITY_IMPERSONATION is 0x0002_0000, DELEGATION 0x0003_0000).
        assert_eq!(PIPE_CLIENT_QOS & 0x0010_0000, 0x0010_0000);
        assert_eq!(PIPE_CLIENT_QOS & 0x0003_0000, 0x0001_0000);
    }

    #[test]
    fn a_launch_that_lost_the_election_retries_inside_a_bounded_window() {
        let plan = RetryPlan { deadline_ms: 100, interval_ms: 0, attempt_ms: 20 };

        // The primary is still creating its pipe: the third attempt succeeds instead of the launch
        // giving up and opening a second workspace.
        let mut attempts = 0;
        let outcome = retry_handoff(
            plan,
            || 0,
            || {
                attempts += 1;
                if attempts < 3 { HandoffAttempt::NotReady } else { HandoffAttempt::Forwarded }
            },
            || true,
        );
        assert_eq!(outcome, RetryOutcome::Forwarded);
        assert_eq!(attempts, 3);

        // A live primary that never answers stops at the deadline instead of hanging forever.
        let clock = std::cell::Cell::new(0u64);
        let mut attempts = 0;
        let outcome = retry_handoff(
            plan,
            || clock.get(),
            || {
                attempts += 1;
                clock.set(clock.get() + 40);
                HandoffAttempt::NotReady
            },
            || true,
        );
        assert_eq!(outcome, RetryOutcome::Deadline);
        assert_eq!(attempts, 3, "100 ms with 40 ms per attempt");

        // A primary that exits frees the instance at once: no need to wait the deadline out.
        let mut attempts = 0;
        let outcome = retry_handoff(
            plan,
            || 0,
            || {
                attempts += 1;
                HandoffAttempt::NotReady
            },
            || false,
        );
        assert_eq!(outcome, RetryOutcome::PrimaryGone);
        assert_eq!(attempts, 1);

        // The attempt itself can report that the primary disappeared.
        assert_eq!(
            retry_handoff(plan, || 0, || HandoffAttempt::PrimaryGone, || true),
            RetryOutcome::PrimaryGone
        );

        // The default budget leaves room for a primary that is still starting a listener.
        let default = RetryPlan::default();
        assert!(default.deadline_ms >= 1_000);
        assert!(default.attempt_ms >= 1 && default.interval_ms >= 1);
    }
}
