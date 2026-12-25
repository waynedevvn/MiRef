//! The headless host: one `Core`, one sync endpoint, commands in, JSON lines out.
use crate::identity::{CLIENT_ID, KeyDevice, KeyFile, LocalSignIn, encode_hex};
use crate::net::{apply_net_out, map_sync_event, to_user_info};
use crate::store::{FolderStore, HostBlobs};
use anyhow::{Context, Result, anyhow, bail, ensure};
use ref_core::access::{self, Role, SignedAccess};
use ref_core::settings::Value as Setting;
use ref_core::{Core, Effect, Event, akey, auth, devsync, fixtures, keep, library, net};
use ref_sync::{SyncConfig, SyncEvent, SyncHandle, UserInfo};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// How often the core gets `Event::Tick` (flushes edits, presence, blob wants), as on desktop.
pub const TICK: Duration = Duration::from_millis(150);

/// [`TICK`], or `MIREF_HOST_TICK_MS` (e.g. 1000 to act like the web app's 1 Hz tick in a measurement).
fn tick_every() -> Duration {
    std::env::var("MIREF_HOST_TICK_MS").ok().and_then(|v| v.parse().ok()).map_or(TICK, Duration::from_millis)
}
/// Shortest gap between two sends of local edits, as on web and desktop (send right after a change).
const SEND_GAP: Duration = Duration::from_millis(50);
/// Tag of the forged `Append`; the core ignores an `Ack` it does not know.
const FORGE_TAG: u32 = 0xF000_0001;
const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

/// Command-line options.
#[derive(Clone, Debug)]
pub struct Options {
    /// Folder for the key file and the core's library.
    pub data: PathBuf,
    /// Relay URL (`iroh-relay --dev` prints `http://localhost:3340`).
    pub relay: String,
    /// Images placed on a new board.
    pub images: Option<PathBuf>,
    /// Guest link permission.
    pub role: Role,
    /// Guest link waits for `approve`.
    pub approval: bool,
    /// Join this guest link as a native guest instead of hosting.
    pub join: Option<String>,
    /// Display name (owner) or guest name.
    pub name: String,
    /// Owner account email (local sign-in).
    pub email: String,
    /// Title of a new board.
    pub title: String,
    /// Keeper address, `<node id>@<relay url>`.
    pub keeper: Option<String>,
    /// Leave the Connection setting on "LAN only" (no `internet`, no relay URL in the settings).
    pub lan_only: bool,
    /// Write the JWKS of the local sign-in here, so a test keeper (`--certs`) accepts this host's tokens.
    pub certs_out: Option<PathBuf>,
    /// Start on Home: no board is opened or hosted (devsync tests; boards come from the `new-board` family of commands).
    pub home: bool,
    /// Several hosts of one account share the Google key in this folder, and this host keeps its account key in
    /// `<data>/account-key.json` and answers the core's key requests. Without it the host has no account key.
    pub account_dir: Option<PathBuf>,
    /// The sign-in has no ID token to give (`TokenQuiet` gets none, `Token` fails), as a desktop after an hour.
    pub no_token: bool,
    /// Home start: save "the keeper supports devsync" as an earlier Hello would have (`sync/devsync.json`), unless the
    /// file exists. A device without any board never gets a Hello on the account connection, so it never learns it.
    pub assume_supported: bool,
    /// Behave as an app from before small copies of pictures.
    pub no_small: bool,
}

enum Sync {
    Idle,
    Running { handle: SyncHandle, rx: mpsc::Receiver<SyncEvent>, user: UserInfo, relay: Option<String> },
}

pub struct Host {
    core: Core,
    opts: Options,
    library_root: PathBuf,
    key_path: PathBuf,
    node: String,
    seed: u64,
    sign_in: Option<LocalSignIn>,
    keyfile: Option<KeyFile>,
    signed_in: bool,
    sync: Sync,
    /// Transport `Started` reached the core; emit `ready` and make the first link after it.
    started: bool,
    ready_sent: bool,
    links: Vec<String>,
    peers: BTreeMap<String, String>,
    peer_paths: BTreeMap<String, ref_sync::PeerPath>,
    seen: BTreeSet<String>,
    last_tick: Instant,
    tick: Duration,
    last_send: Instant,
    trace: KeepTrace,
}

/// Keeper traffic with times since the host started, for `keep-state` (the bot's step 5 timeline).
/// Runs of the same frame kind are merged into one line with a count, so a long catch-up stays short.
struct KeepTrace {
    t0: Instant,
    lines: Vec<Value>,
}

impl KeepTrace {
    const MAX: usize = 200;

    fn ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    /// `took_us`: time the core spent on it (0 for frames going out).
    fn note(&mut self, what: String, took_us: u64) {
        let ms = self.ms();
        if let Some(last) = self.lines.last_mut()
            && last["what"] == what.as_str()
        {
            last["n"] = json!(last["n"].as_u64().unwrap_or(1) + 1);
            last["lastMs"] = json!(ms);
            last["us"] = json!(last["us"].as_u64().unwrap_or(0) + took_us);
            return;
        }
        if self.lines.len() < Self::MAX {
            self.lines.push(json!({ "ms": ms, "what": what, "n": 1, "lastMs": ms, "us": took_us }));
        }
    }
}

/// Which board a trace line is about.
fn of(board: &str) -> String {
    format!(" @{}", board.get(board.len().saturating_sub(4)..).unwrap_or(board))
}

/// Short name of a frame going to the keeper: `out:Append`, ...
fn to_keeper_name(bytes: &[u8]) -> String {
    use ref_keep::wire::ToKeeper as T;
    let name = match ref_keep::wire::decode::<T>(bytes) {
        Ok(T::Hello { .. }) => "Hello",
        Ok(T::Open { .. }) => "Open",
        Ok(T::Close { .. }) => "Close",
        Ok(T::Put { .. }) => "Put",
        Ok(T::PutV2 { .. }) => "PutV2",
        Ok(T::Append { .. }) => "Append",
        Ok(T::Compact { .. }) => "Compact",
        Ok(T::Heads { .. }) => "Heads",
        Ok(T::Blobs { .. }) => "Blobs",
        Ok(T::Account { .. }) => "Account",
        Ok(T::CardPut { .. }) => "CardPut",
        Ok(T::CardGet { .. }) => "CardGet",
        Ok(T::Mine) => "Mine",
        Ok(T::KeyReg { .. }) => "KeyReg",
        Ok(T::AccountResume { .. }) => "AccountResume",
        Ok(T::DeviceAsk { .. }) => "DeviceAsk",
        Ok(T::DeviceAnswer { .. }) => "DeviceAnswer",
        Err(_) => "?",
    };
    format!("out:{name}")
}

/// Short name of a frame from the keeper: `in:Entry`, `in:Opened head 12`, ...
fn from_keeper_name(bytes: &[u8]) -> String {
    use ref_keep::wire::FromKeeper as F;
    match ref_keep::wire::decode::<F>(bytes) {
        Ok(F::Hello { .. }) => "in:Hello".into(),
        Ok(F::Opened { state, .. }) => format!("in:Opened head {} snap {}", state.head_seq, state.snap_seq),
        Ok(F::Refused { why, .. }) => format!("in:Refused {why}"),
        Ok(F::Record { .. }) => "in:Record".into(),
        Ok(F::Entry { entry, .. }) => format!("in:Entry kind {}", entry.kind),
        Ok(F::Ack { seq, .. }) => format!("in:Ack {seq}"),
        Ok(F::Nack { why, .. }) => format!("in:Nack {why}"),
        Ok(F::Heads { .. }) => "in:Heads".into(),
        Ok(F::Blobs { ids, .. }) => format!("in:Blobs {}", ids.len()),
        Ok(F::Account { .. }) => "in:Account".into(),
        Ok(F::Mine { .. }) => "in:Mine".into(),
        Ok(F::CardAck { why, .. }) => format!("in:CardAck {why}"),
        Ok(F::Card { .. }) => "in:Card".into(),
        Ok(F::KeyReg { why, .. }) => format!("in:KeyReg {why}"),
        Ok(F::DeviceAck { why, .. }) => format!("in:DeviceAck {why}"),
        Ok(F::DeviceAsk { .. }) => "in:DeviceAsk".into(),
        Ok(F::DeviceAnswer { .. }) => "in:DeviceAnswer".into(),
        Ok(F::DeviceGone { .. }) => "in:DeviceGone".into(),
        Err(_) => "in:?".into(),
    }
}

/// Print one JSON line on stdout.
pub fn emit(value: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Owner => "owner",
        Role::Manager => "manager",
        Role::Editor => "edit",
        Role::Viewer => "view",
        Role::Commenter => "comment",
    }
}

pub fn parse_role(raw: &str) -> Result<Role> {
    match raw {
        "view" | "viewer" => Ok(Role::Viewer),
        "comment" | "commenter" => Ok(Role::Commenter),
        "edit" | "editor" => Ok(Role::Editor),
        other => bail!("role must be view, comment or edit, not {other:?}"),
    }
}

impl Host {
    pub fn start(opts: Options) -> Result<Self> {
        std::fs::create_dir_all(&opts.data).with_context(|| format!("create {}", opts.data.display()))?;
        let library_root = opts.data.join("library");
        let key_path = opts.data.join("node.key");
        let device = KeyDevice::open(key_path.clone(), &opts.name)?;
        let node = device.node().to_owned();
        let digest = blake3::hash(node.as_bytes());
        let seed = u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8 bytes")) | 1;
        let mut core = Core::new(Box::new(FolderStore::with_lock_dir(library_root.clone(), opts.data.join("locks"))), seed);
        core.set_system_locales(vec!["en-US".into()]);
        core.set_device(Box::new(device));
        let mut sign_in = match (&opts.join, &opts.account_dir) {
            (Some(_), _) => None,
            (None, Some(dir)) => Some(LocalSignIn::shared(dir, &opts.name, &opts.email)?),
            (None, None) => Some(LocalSignIn::new(&opts.name, &opts.email)),
        };
        let keyfile = opts.account_dir.is_some().then(|| KeyFile(opts.data.join("account-key.json")));
        if let (Some(path), Some(sign_in)) = (&opts.certs_out, sign_in.as_mut()) {
            std::fs::write(path, sign_in.certs()?).with_context(|| format!("write {}", path.display()))?;
        }
        let mut host = Self {
            core,
            opts,
            library_root,
            key_path,
            node,
            seed,
            sign_in,
            keyfile,
            signed_in: true,
            sync: Sync::Idle,
            started: false,
            ready_sent: false,
            links: Vec::new(),
            peers: BTreeMap::new(),
            peer_paths: BTreeMap::new(),
            seen: BTreeSet::new(),
            last_tick: Instant::now(),
            tick: tick_every(),
            last_send: Instant::now(),
            trace: KeepTrace { t0: Instant::now(), lines: Vec::new() },
        };
        host.dispatch(Event::Viewport([0., 0., 1440., 900.]));
        if host.opts.lan_only {
            // Internet is the default Connection, so LAN only has to be set explicitly.
            host.dispatch(Event::Set("syncConnection".into(), Setting::Text("lan".into())));
        } else {
            host.dispatch(Event::Set("syncConnection".into(), Setting::Text("internet".into())));
            host.dispatch(Event::Set("syncRelayUrl".into(), Setting::Text(host.opts.relay.clone())));
        }
        if host.opts.assume_supported {
            let file = host.library_root.join("sync/devsync.json");
            if !file.exists() {
                std::fs::create_dir_all(file.parent().expect("has a parent"))?;
                std::fs::write(&file, br#"{"supported":true}"#)?;
            }
        }
        if let (Some(addr), true) = (host.opts.keeper.clone(), host.opts.home) {
            // The account work picks its keeper like a desktop start without a board: from the saved link keeper.
            let file = host.library_root.join("sync/keeper.txt");
            std::fs::create_dir_all(file.parent().expect("has a parent"))?;
            std::fs::write(&file, addr.as_bytes())?;
        }
        if let Some(addr) = host.opts.keeper.clone() {
            let effects = keep::set_keeper(&mut host.core, Some(addr));
            host.run(effects);
        }
        host.dispatch(Event::Set("displayName".into(), Setting::Text(host.opts.name.clone())));
        if let Some(link) = host.opts.join.clone() {
            host.dispatch(Event::OpenLink(link));
        } else {
            let user = host.sign_in.as_ref().map(|s| s.user.clone());
            host.dispatch(Event::Auth(auth::In::Status { user, client_id: CLIENT_ID.into() }));
            if host.opts.home {
                return Ok(host);
            }
            let board = host.open_or_create_board()?;
            let effects = ref_core::sync::host(&mut host.core, &board);
            host.run(effects);
        }
        Ok(host)
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    /// The first board of the library, or a new one from the core fixtures and the given images.
    fn open_or_create_board(&mut self) -> Result<String> {
        if let Some(summary) = library::list(&self.core).into_iter().next() {
            self.dispatch(Event::OpenBoard(summary.id.clone()));
            ensure!(self.core.board_id() == Some(summary.id.as_str()), "could not open board {}", summary.id);
            return Ok(summary.id);
        }
        let title = self.opts.title.clone();
        self.create_fixture_board(&title)
    }

    /// A new open board from the core fixtures, with the given images or a solid PNG for each plate.
    fn create_fixture_board(&mut self, title: &str) -> Result<String> {
        let effects = library::create_fixture(&mut self.core, title, fixtures::board_items());
        self.run(effects);
        let board = self.core.board_id().map(str::to_owned).context("could not create the fixture board")?;
        let mut given = Vec::new();
        if let Some(dir) = self.opts.images.clone() {
            for path in image_files(&dir)? {
                let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                given.push(name.clone());
                self.dispatch(Event::File { purpose: "add-media".into(), name, bytes });
            }
        }
        // Every fixture plate gets real media: a given image of the same name, else a small solid PNG.
        for (index, (name, [_, _, w, h])) in fixtures::ART.iter().enumerate() {
            if given.iter().any(|g| g == name) { continue; }
            let bytes = solid_png((w / 10.).round().max(1.) as u32, (h / 10.).round().max(1.) as u32, plate_color(index));
            self.dispatch(Event::File { purpose: "add-media".into(), name: (*name).to_owned(), bytes });
        }
        let effects = fixtures::place_imported(&mut self.core);
        self.run(effects);
        let effects = library::save(&mut self.core);
        self.run(effects);
        Ok(board)
    }

    fn board(&self) -> Result<String> {
        self.core.board_id().map(str::to_owned).context("no board open")
    }

    // ------------------------------------------------------------ core loop

    fn dispatch_raw(&mut self, event: Event) -> Vec<Effect> {
        let state = self.core.ui_state(false, false);
        self.core.dispatch(event, &state)
    }

    pub fn dispatch(&mut self, event: Event) {
        let effects = self.dispatch_raw(event);
        self.run(effects);
    }

    /// Carry out effects; replies from the transport and sign-in go back into the core in order.
    pub fn run(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            let replies = match effect {
                Effect::Net(out) => self.run_net(out),
                Effect::Auth(out) => self.run_auth(out),
                // A tab-capable core asks its shell to open a board (a remote board that arrived, say).
                Effect::OpenIntent(intent) => {
                    let effects = self.core.execute_open(intent.source);
                    queue.extend(effects);
                    Vec::new()
                }
                Effect::Copy(text) => {
                    if ref_core::sync::parse_board_link(&text).is_ok_and(|l| l.grant.is_some()) {
                        self.links.push(text.clone());
                        emit(json!({ "type": "link", "url": text }));
                    }
                    Vec::new()
                }
                Effect::Error(message) => {
                    emit(json!({ "type": "coreError", "message": message }));
                    Vec::new()
                }
                Effect::Notice(message) => {
                    emit(json!({ "type": "notice", "message": message }));
                    Vec::new()
                }
                Effect::MakeSmall(_) if self.opts.no_small => Vec::new(),
                Effect::MakeSmall(job) => {
                    let store = crate::store::FolderStore::new(self.library_root.clone());
                    let made = job.assets.iter().filter_map(|asset| ref_core::small::make_stored(&store, &job.board, asset)).collect();
                    vec![Event::SmallMade { board: job.board, made }]
                }
                _ => Vec::new(),
            };
            for event in replies {
                queue.extend(self.dispatch_raw(event));
            }
        }
        if self.started && !self.ready_sent {
            self.ready_sent = true;
            self.on_ready();
        }
    }

    fn on_ready(&mut self) {
        let board = self.core.board_id().unwrap_or_default().to_owned();
        let ticket = match &self.sync {
            Sync::Running { handle, .. } => handle.ticket(),
            Sync::Idle => String::new(),
        };
        let is_manager = self.record(&board).is_some_and(|r| access::can_manage(&r, &self.node));
        emit(json!({
            "type": "ready", "node": self.node, "board": board, "ticket": ticket,
            "mode": if self.opts.join.is_none() && is_manager { "owner" } else { "guest" },
        }));
        if self.opts.join.is_none() && is_manager && !self.opts.home {
            let (role, approval) = (self.opts.role, self.opts.approval);
            if let Err(error) = self.make_link(role, approval) {
                emit(json!({ "type": "coreError", "message": error.to_string() }));
            }
        }
    }

    fn make_link(&mut self, role: Role, approval: bool) -> Result<String> {
        let board = self.board()?;
        let before = self.links.len();
        let effects = access::create_link(&mut self.core, &board, role, approval)?;
        self.run(effects);
        self.links.get(before).cloned().context("the core made no guest link")
    }

    fn run_net(&mut self, out: net::Out) -> Vec<Event> {
        match out {
            net::Out::Start { board, user, relay_url } => {
                if let Sync::Running { handle, user: current, relay, .. } = &mut self.sync
                    && *relay == relay_url
                    && !handle.is_stopped()
                {
                    *current = to_user_info(&user);
                    handle.update_user(current.clone());
                    let ticket = if board.is_empty() { handle.ticket() } else { handle.ticket_for_board(&board) };
                    return vec![Event::Net(net::In::Started { board, node: handle.node_id(), ticket })];
                }
                self.stop_sync();
                let user = to_user_info(&user);
                let cfg = SyncConfig {
                    key_path: self.key_path.clone(),
                    relay_url: relay_url.clone(),
                    user: user.clone(),
                    blobs: Arc::new(HostBlobs { root: self.library_root.clone() }),
                };
                // No LAN beacon: the host talks through the relay (and the direct paths iroh finds).
                match ref_sync::start_without_beacon(cfg) {
                    Ok((handle, rx)) => {
                        // The core's `Out::Keeper` comes with `Start` and sets the keeper on this handle.
                        let ticket = if board.is_empty() { handle.ticket() } else { handle.ticket_for_board(&board) };
                        let started = net::In::Started { board, node: handle.node_id(), ticket };
                        self.sync = Sync::Running { handle, rx, user, relay: relay_url };
                        self.started = true;
                        vec![Event::Net(started)]
                    }
                    Err(error) => vec![Event::Net(net::In::Error(format!("{error:#}")))],
                }
            }
            net::Out::UpdateUser { user } => {
                if let Sync::Running { handle, user: current, .. } = &mut self.sync {
                    *current = to_user_info(&user);
                    handle.update_user(current.clone());
                }
                Vec::new()
            }
            // No board started the transport: the signed-in account does (as the desktop broker does).
            net::Out::KeepAccount { addr: Some(addr) } if matches!(self.sync, Sync::Idle) && self.signed_in && self.sign_in.is_some() => {
                let email = self.sign_in.as_ref().map(|s| s.user.email.clone()).unwrap_or_default();
                let user = net::PeerUser { name: self.opts.name.clone(), email, color: "#4a90d9".into(), picture: String::new() };
                let relay_url = (!self.opts.lan_only).then(|| self.opts.relay.clone());
                let events = self.run_net(net::Out::Start { board: String::new(), user, relay_url });
                if let Sync::Running { handle, .. } = &self.sync {
                    if let Some(keeper) = self.opts.keeper.clone() {
                        handle.keeper_set(Some(keeper));
                    }
                    handle.keeper_account(Some(addr));
                }
                self.trace.note("out:account on (started the transport)".into(), 0);
                events
            }
            other => {
                match &other {
                    net::Out::KeepOpen { board, after, .. } => self.trace.note(format!("out:Open after {after}{}", of(board)), 0),
                    net::Out::KeepClose { board } => self.trace.note(format!("out:Close{}", of(board)), 0),
                    net::Out::KeepSend { board, frame } => {
                        self.trace.note(format!("{}{}", to_keeper_name(frame), of(board)), 0);
                    }
                    net::Out::KeepBlobs { board, blobs } => self.trace.note(format!("out:blobs {}{}", blobs.len(), of(board)), 0),
                    net::Out::KeepAccount { addr } => {
                        self.trace.note(format!("out:account {}", if addr.is_some() { "on" } else { "off" }), 0);
                    }
                    net::Out::KeepAccountSend { frame } => self.trace.note(to_keeper_name(frame), 0),
                    _ => {}
                }
                if let Sync::Running { handle, user, .. } = &self.sync {
                    apply_net_out(handle, user, other);
                }
                Vec::new()
            }
        }
    }

    fn run_auth(&mut self, out: auth::Out) -> Vec<Event> {
        let Some(sign_in) = self.sign_in.as_mut() else {
            // A guest host has no account; guest links do not need one.
            return match out {
                auth::Out::Token { .. } | auth::Out::SignIn => {
                    vec![Event::Auth(auth::In::Failed("This host joins with guest links only.".into()))]
                }
                _ => Vec::new(),
            };
        };
        let status = |signed_in: bool, user: &auth::User| auth::In::Status { user: signed_in.then(|| user.clone()), client_id: CLIENT_ID.into() };
        let reply = match out {
            auth::Out::Status => Ok(status(self.signed_in, &sign_in.user)),
            auth::Out::SignIn => {
                self.signed_in = true;
                Ok(status(true, &sign_in.user))
            }
            auth::Out::SignOut => {
                self.signed_in = false;
                Ok(status(false, &sign_in.user))
            }
            auth::Out::TokenQuiet { .. } if self.opts.no_token || !self.signed_in => Ok(auth::In::NoToken),
            auth::Out::Token { .. } if self.opts.no_token || !self.signed_in => Ok(auth::In::Failed("No ID token on this host.".into())),
            auth::Out::Token { nonce } | auth::Out::TokenQuiet { nonce } => sign_in.token(&nonce).map(|token| auth::In::Token { nonce, token }),
            auth::Out::FetchCerts => sign_in.certs().map(auth::In::Certs),
            auth::Out::CancelSignIn => return Vec::new(),
            auth::Out::AccountKey { op } => {
                let Some(file) = self.keyfile.as_ref().filter(|_| self.signed_in) else { return Vec::new() };
                let sub = sign_in.user.sub.clone();
                let answer = match op {
                    auth::KeyOp::Load => Ok(file.load(&sub)),
                    auth::KeyOp::Create => file.create(&sub).map(Some),
                    auth::KeyOp::Store { key, key_gen } => file.store(&sub, key, key_gen).map(|()| Some((key, key_gen))),
                };
                Ok(match answer {
                    Ok(found) => auth::In::AccountKey {
                        sub,
                        key: found.map(|f| f.0),
                        key_gen: found.map_or(0, |f| f.1),
                        problem: None,
                    },
                    Err(_) => auth::In::AccountKey { sub, key: None, key_gen: 0, problem: Some(auth::StoreProblem::Other("key file".into())) },
                })
            }
        };
        vec![Event::Auth(reply.unwrap_or_else(|e| auth::In::Failed(e.to_string())))]
    }

    /// Drain transport events into the core and tick it. Call often.
    pub fn pump(&mut self) {
        let mut events = Vec::new();
        let mut stopped = false;
        let mut ended = false;
        if let Sync::Running { rx, handle, .. } = &self.sync {
            // Read before draining: a node that stops itself (relay never online) sends its error first.
            ended = handle.is_stopped();
            loop {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        stopped = true;
                        break;
                    }
                }
            }
        }
        for event in events {
            self.observe(&event);
            let what = match &event {
                SyncEvent::KeeperUp { board } => Some(format!("in:up{}", of(board))),
                SyncEvent::KeeperDown { board } => Some(format!("in:down{}", of(board))),
                SyncEvent::KeeperFrame { board, bytes } => Some(format!("{}{}", from_keeper_name(bytes), of(board))),
                SyncEvent::KeeperAccountUp => Some("in:accountUp".to_owned()),
                SyncEvent::KeeperAccountFrame { bytes } => Some(from_keeper_name(bytes)),
                SyncEvent::KeptBlob { .. } => Some("in:keptBlob".to_owned()),
                SyncEvent::BlobReady { .. } => Some("in:blobReady".to_owned()),
                _ => None,
            };
            let at = Instant::now();
            if let Some(incoming) = map_sync_event(event) {
                self.dispatch(Event::Net(incoming));
            }
            if let Some(what) = what {
                self.trace.note(what, at.elapsed().as_micros() as u64);
            }
        }
        if stopped {
            self.sync = Sync::Idle;
            emit(json!({ "type": "syncStopped" }));
            self.dispatch(Event::Net(net::In::Error(ref_core::i18n::tr("Live sync stopped.").into_owned())));
        } else if ended {
            self.sync = Sync::Idle;
            emit(json!({ "type": "syncStopped" }));
        }
        if self.last_tick.elapsed() >= self.tick {
            self.last_tick = Instant::now();
            self.dispatch(Event::Tick);
        }
        if self.last_send.elapsed() >= SEND_GAP {
            let effects = self.core.send_pending();
            if !effects.is_empty() {
                self.last_send = Instant::now();
                self.run(effects);
            }
        }
    }

    /// Transport-level bookkeeping for `state`, plus event lines for test scripts.
    fn observe(&mut self, event: &SyncEvent) {
        match event {
            SyncEvent::PeerUp { node, user, .. } => {
                self.peers.insert(node.clone(), user.name.clone());
                emit(json!({ "type": "peerUp", "node": node, "name": user.name }));
            }
            SyncEvent::PeerDown { node, .. } => {
                self.peers.remove(node);
                self.peer_paths.remove(node);
                emit(json!({ "type": "peerDown", "node": node }));
            }
            SyncEvent::PeerPath { node, path, .. } => {
                self.peer_paths.insert(node.clone(), *path);
            }
            SyncEvent::PeerSeen { node, .. } => {
                if self.seen.insert(node.clone()) {
                    emit(json!({ "type": "peerSeen", "node": node }));
                }
            }
            SyncEvent::DocUpdate { node, bytes, .. } => {
                emit(json!({ "type": "docUpdate", "node": node, "bytes": bytes.len() }));
            }
            SyncEvent::BlobReady { hash, .. } => emit(json!({ "type": "blobReady", "hash": hash })),
            SyncEvent::Error(message) => emit(json!({ "type": "syncError", "message": message })),
            _ => {}
        }
    }

    fn stop_sync(&mut self) {
        self.peer_paths.clear();
        if let Sync::Running { handle, .. } = std::mem::replace(&mut self.sync, Sync::Idle) {
            handle.shutdown();
        }
    }

    /// Save the board, release its lock, and stop the endpoint.
    pub fn shutdown(&mut self) {
        if self.core.board().is_some() && !ref_core::sync::read_only(&self.core) {
            let effects = library::save(&mut self.core);
            self.run(effects);
        }
        let effects = library::close_board(&mut self.core);
        self.run(effects);
        self.stop_sync();
    }

    // ------------------------------------------------------------ commands

    /// Run one stdin line. Returns `false` on `quit`.
    pub fn command(&mut self, line: &str) -> bool {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return true;
        }
        let (cmd, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let result = match cmd {
            "quit" | "exit" => return false,
            "state" => {
                emit(self.state());
                return true;
            }
            "move" => self.cmd_move(rest),
            "note" => self.cmd_note(rest),
            "approve" => self.cmd_approve(rest),
            "deny" => self.with_node(rest, access::deny),
            "revoke" => self.cmd_revoke(rest),
            "remove-guest" => self.with_node(rest, access::remove_guest),
            "link" => self.cmd_link(rest),
            "forge-move" => self.cmd_forge_move(rest),
            "add-image" => self.cmd_add_image(rest),
            "delete" => self.cmd_delete(rest),
            "text" => self.cmd_text(rest),
            "set-guest-role" => self.cmd_set_guest_role(rest),
            "blob" => self.cmd_blob(rest),
            "doc-hash" => self.cmd_doc_hash(),
            "keep" => self.cmd_keep(rest),
            "keep-state" => self.cmd_keep_state(),
            "retry" => self.cmd_retry(),
            "new-board" => self.cmd_new_board(rest),
            "close-board" => self.act(library::close_board),
            "open-board" => self.cmd_open_board(rest),
            "boards" => self.cmd_boards(),
            "remote" => self.cmd_remote(),
            "refresh" => self.act(devsync::refresh),
            "open-remote" => self.cmd_open_remote(rest),
            "akey" => self.cmd_akey(),
            "approve-device" => self.cmd_device(rest, true),
            "refuse-device" => self.cmd_device(rest, false),
            "ask-again" => self.act(akey::request_key),
            "enter-code" => self.cmd_enter_code(rest),
            "recovery-code" => Ok(json!({ "code": akey::recovery_code(&self.core) })),
            "mark-code-saved" => self.act(akey::mark_code_saved),
            "delete-board" => self.cmd_delete_board(rest),
            "stop-sharing" => self.cmd_stop_sharing(rest),
            "sign-out" => self.act(auth::sign_out),
            "sign-in" => self.act(|core| auth::sign_in(core, None)),
            "claim" => self.cmd_claim(rest),
            "help" => Ok(json!({ "commands": [
                "move <name> <dx> <dy>", "note <text>", "approve <node> [view|edit]", "deny <node>",
                "revoke <link id or url>", "remove-guest <node>", "link [view|edit] [approval]", "state",
                "forge-move <name> <dx> <dy>", "add-image <path>", "delete <name>", "text <name> <text>",
                "set-guest-role <node> view|edit", "blob <hash>", "doc-hash", "keep on|off", "keep-state", "retry", "quit",
                "new-board <title> [plain]", "close-board", "open-board <id|title>", "boards", "remote", "refresh",
                "open-remote <title|keep>", "akey", "approve-device [id]", "refuse-device [id]", "ask-again",
                "enter-code <code>", "recovery-code", "mark-code-saved", "delete-board <id|title> device|online",
                "stop-sharing <id|title>", "sign-out", "sign-in", "claim yes|no"] })),
            other => Err(anyhow!("unknown command {other:?} (try help)")),
        };
        match result {
            Ok(mut extra) => {
                if let Some(map) = extra.as_object_mut() {
                    map.insert("type".into(), "reply".into());
                    map.insert("cmd".into(), cmd.into());
                    map.insert("ok".into(), true.into());
                }
                emit(extra);
            }
            Err(error) => emit(json!({ "type": "reply", "cmd": cmd, "ok": false, "message": error.to_string() })),
        }
        true
    }

    // ------------------------------------------------------------ account and Home commands (devsync tests)

    fn act(&mut self, f: impl FnOnce(&mut Core) -> Vec<Effect>) -> Result<Value> {
        let effects = f(&mut self.core);
        self.run(effects);
        Ok(json!({}))
    }

    /// A board of the library by id or by title.
    fn find_board(&self, key: &str) -> Result<String> {
        let boards = library::list(&self.core);
        boards.iter().find(|b| b.id == key).or_else(|| boards.iter().find(|b| b.title == key))
            .map(|b| b.id.clone()).with_context(|| format!("no board {key:?}"))
    }

    /// `new-board <title> [plain]`: a fixture board with images, or a plain one with one note. It opens.
    fn cmd_new_board(&mut self, rest: &str) -> Result<Value> {
        let (title, plain) = rest.strip_suffix(" plain").map_or((rest, false), |t| (t, true));
        ensure!(!title.is_empty(), "new-board <title> [plain]");
        let id = if plain {
            let effects = library::create(&mut self.core, title, "");
            self.run(effects);
            let id = self.core.board_id().map(str::to_owned).context("could not create the board")?;
            self.dispatch(Event::Paste(format!("note of {title}")));
            let effects = library::save(&mut self.core);
            self.run(effects);
            id
        } else {
            self.create_fixture_board(title)?
        };
        Ok(json!({ "id": id }))
    }

    fn cmd_open_board(&mut self, rest: &str) -> Result<Value> {
        let id = self.find_board(rest)?;
        self.dispatch(Event::OpenBoard(id.clone()));
        ensure!(self.core.board_id() == Some(id.as_str()), "could not open board {id}");
        Ok(json!({ "id": id }))
    }

    fn cmd_boards(&self) -> Result<Value> {
        let boards: Vec<Value> = library::list(&self.core).into_iter().map(|b| json!({
            "id": b.id, "title": b.title,
            "state": format!("{:?}", devsync::local_state(&self.core, &b.id)),
            "onlineCopy": devsync::online_copy(&self.core, &b.id),
        })).collect();
        Ok(json!({ "boards": boards, "open": self.core.board_id() }))
    }

    fn cmd_remote(&self) -> Result<Value> {
        let remote: Vec<Value> = devsync::remote_boards(&self.core).into_iter().map(|r| json!({
            "keep": encode_hex(&r.keep), "board": r.board, "title": r.title,
        })).collect();
        let counts = devsync::counts(&self.core).map(|c| json!({ "active": c.active, "off": c.off, "limit": c.limit }));
        Ok(json!({
            "enabled": devsync::enabled(&self.core), "remote": remote, "unreadable": devsync::unreadable(&self.core),
            "hidden": devsync::hidden(&self.core), "counts": counts,
            "opening": devsync::opening(&self.core).map(|k| encode_hex(&k)),
            "claim": devsync::claim_question(&self.core).map(|c| c.first_email),
            "trace": self.trace.lines,
        }))
    }

    /// `open-remote <title|keep id>`
    fn cmd_open_remote(&mut self, rest: &str) -> Result<Value> {
        let found = devsync::remote_boards(&self.core).into_iter()
            .find(|r| encode_hex(&r.keep) == rest || r.title == rest).with_context(|| format!("no remote board {rest:?}"))?;
        let effects = devsync::open_remote(&mut self.core, found.keep);
        self.run(effects);
        Ok(json!({ "board": found.board }))
    }

    fn cmd_akey(&self) -> Result<Value> {
        let (kind, code, left, problem) = match akey::state(&self.core) {
            akey::KeyState::Off => ("off", None, 0, None),
            akey::KeyState::Checking => ("checking", None, 0, None),
            akey::KeyState::Ready => ("ready", None, 0, None),
            akey::KeyState::Asking { code, left_ms } => ("asking", Some(code), left_ms, None),
            akey::KeyState::Problem(p) => ("problem", None, 0, Some(format!("{p:?}"))),
        };
        let requests: Vec<Value> = akey::requests(&self.core).into_iter().map(|r| json!({
            "id": encode_hex(&r.id), "name": r.name, "code": r.code, "leftMs": r.left_ms, "clash": r.clash,
        })).collect();
        Ok(json!({
            "state": kind, "code": code, "leftMs": left, "problem": problem, "requests": requests,
            "hasRecoveryCode": akey::recovery_code(&self.core).is_some(), "codeSaved": akey::code_saved(&self.core),
            "trace": self.trace.lines,
        }))
    }

    /// `approve-device [id]` / `refuse-device [id]`: the first open request when no id is given.
    fn cmd_device(&mut self, rest: &str, approve: bool) -> Result<Value> {
        let requests = akey::requests(&self.core);
        let found = requests.iter().find(|r| rest.is_empty() || encode_hex(&r.id) == rest).context("no such request")?;
        let id = found.id;
        let effects = if approve { akey::approve(&mut self.core, id) } else { akey::refuse(&mut self.core, id) };
        self.run(effects);
        Ok(json!({ "id": encode_hex(&id) }))
    }

    fn cmd_enter_code(&mut self, rest: &str) -> Result<Value> {
        match akey::enter_code(&mut self.core, rest) {
            Ok(effects) => {
                self.run(effects);
                Ok(json!({}))
            }
            Err(error) => bail!("{error:?}"),
        }
    }

    fn cmd_delete_board(&mut self, rest: &str) -> Result<Value> {
        let (key, mode) = rest.rsplit_once(' ').context("delete-board <id|title> device|online")?;
        let mode = match mode {
            "device" => devsync::DeleteMode::DeviceOnly,
            "online" => devsync::DeleteMode::OnlineToo,
            other => bail!("unknown mode {other:?}"),
        };
        let id = self.find_board(key.trim())?;
        let effects = devsync::delete(&mut self.core, &id, mode);
        self.run(effects);
        Ok(json!({ "id": id }))
    }

    fn cmd_stop_sharing(&mut self, rest: &str) -> Result<Value> {
        let id = self.find_board(rest)?;
        let effects = ref_core::sync::stop_sharing(&mut self.core, &id);
        self.run(effects);
        Ok(json!({ "id": id }))
    }

    fn cmd_claim(&mut self, rest: &str) -> Result<Value> {
        let yes = rest == "yes";
        self.act(|core| devsync::answer_claim(core, yes))
    }

    /// `retry`: the LAN panel's Retry after a sync error (restarts the transport).
    fn cmd_retry(&mut self) -> Result<Value> {
        let board = self.core.board_id().context("no board open")?.to_owned();
        let effects = ref_core::sync::retry_connect(&mut self.core, &board);
        self.run(effects);
        Ok(json!({}))
    }

    /// Item id for a name (or an id), with its name for `fixtures::select_named`.
    fn find_item(&self, key: &str) -> Result<(String, String)> {
        let board = self.core.board().context("no board open")?;
        let items = board.items();
        let by_name: Vec<_> = items.iter().filter(|n| n.name == key).collect();
        let item = match by_name.as_slice() {
            [one] => **one,
            [] => *items.iter().find(|n| n.id == key).with_context(|| format!("no item named {key:?}"))?,
            _ => bail!("{} items are named {key:?}", by_name.len()),
        };
        Ok((item.id.clone(), item.name.clone()))
    }

    fn position(&self, id: &str) -> Option<(f64, f64)> {
        self.core.board()?.get(id).map(|n| (n.x, n.y))
    }

    /// `move <name> <dx> <dy>`: select the item and nudge it through the core (in steps the action allows).
    fn cmd_move(&mut self, rest: &str) -> Result<Value> {
        let (key, dx, dy) = parse_move(rest)?;
        ensure!(!ref_core::sync::read_only(&self.core), "this device cannot edit the board");
        let (id, name) = self.find_item(&key)?;
        let others = self.core.board().map_or(0, |b| b.items().iter().filter(|n| n.name == name).count());
        ensure!(!name.is_empty() && others == 1, "item {id} has no unique name to select it by");
        let before = self.position(&id).context("item vanished")?;
        fixtures::select_named(&mut self.core, &[name.as_str()]);
        ensure!(self.core.selection() == [id.clone()], "could not select {key:?}");
        let (mut left_x, mut left_y) = (dx, dy);
        while left_x != 0 || left_y != 0 {
            let sx = left_x.clamp(-127, 127);
            let sy = left_y.clamp(-127, 127);
            self.dispatch(Event::Run(ref_core::action::Action::Nudge(sx as i8, sy as i8)));
            left_x -= sx;
            left_y -= sy;
        }
        fixtures::clear_selection(&mut self.core);
        let after = self.position(&id).context("item vanished")?;
        ensure!(dx == 0 && dy == 0 || after != before, "the core did not move {key:?} (locked?)");
        Ok(json!({ "id": id, "x": after.0, "y": after.1 }))
    }

    /// `note <text>`: paste the text onto the board as a text item.
    fn cmd_note(&mut self, text: &str) -> Result<Value> {
        ensure!(!text.is_empty(), "note needs text");
        ensure!(!ref_core::sync::read_only(&self.core), "this device cannot edit the board");
        let before: BTreeSet<String> = self.item_ids();
        self.dispatch(Event::Paste(text.into()));
        let added: Vec<String> = self.item_ids().difference(&before).cloned().collect();
        ensure!(added.len() == 1, "the core added {} items", added.len());
        Ok(json!({ "id": added[0] }))
    }

    /// `add-image <path>`: import an image file as the "add images" button does; the core places it.
    fn cmd_add_image(&mut self, rest: &str) -> Result<Value> {
        ensure!(!rest.is_empty(), "add-image <path>");
        ensure!(!ref_core::sync::read_only(&self.core), "this device cannot edit the board");
        let path = Path::new(rest);
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let before = self.item_ids();
        self.dispatch(Event::File { purpose: "add-media".into(), name, bytes });
        let board = self.core.board().context("no board open")?;
        let added: Vec<_> = board.items().into_iter().filter(|n| !before.contains(&n.id)).collect();
        ensure!(added.len() == 1, "the core added {} items", added.len());
        Ok(json!({ "id": added[0].id, "asset": added[0].asset }))
    }

    /// `delete <name>`: select the item and run the Delete action.
    fn cmd_delete(&mut self, rest: &str) -> Result<Value> {
        ensure!(!rest.is_empty(), "delete <name>");
        ensure!(!ref_core::sync::read_only(&self.core), "this device cannot edit the board");
        let (id, name) = self.find_item(rest)?;
        ensure!(!name.is_empty(), "item {id} has no name to select it by");
        fixtures::select_named(&mut self.core, &[name.as_str()]);
        ensure!(self.core.selection() == [id.clone()], "could not select {rest:?}");
        self.dispatch(Event::Run(ref_core::action::Action::Delete));
        fixtures::clear_selection(&mut self.core);
        ensure!(!self.item_ids().contains(&id), "the core did not delete {rest:?} (locked?)");
        Ok(json!({ "id": id }))
    }

    /// `text <name> <text>`: replace an item's text as one typing session in the shell would.
    fn cmd_text(&mut self, rest: &str) -> Result<Value> {
        let (key, text) = rest.split_once(char::is_whitespace).context("text <name> <text>")?;
        ensure!(!ref_core::sync::read_only(&self.core), "this device cannot edit the board");
        let (id, _) = self.find_item(key)?;
        let text = text.trim().to_owned();
        self.dispatch(Event::TextStart);
        self.dispatch(Event::Text(id.clone(), text.clone()));
        self.dispatch(Event::TextEnd);
        let now = self.core.board().and_then(|b| b.get(&id).map(|n| n.text.clone())).context("item vanished")?;
        ensure!(now == text, "the core did not change the text of {key:?}");
        Ok(json!({ "id": id, "text": now }))
    }

    /// `set-guest-role <node> view|edit`: change a guest device's role in the signed record.
    fn cmd_set_guest_role(&mut self, rest: &str) -> Result<Value> {
        let mut parts = rest.split_whitespace();
        let node = parts.next().context("set-guest-role <node> view|edit")?.to_owned();
        let role = parse_role(parts.next().context("set-guest-role <node> view|edit")?)?;
        let board = self.board()?;
        let effects = access::set_guest_role(&mut self.core, &board, &node, role)?;
        self.run(effects);
        Ok(json!({ "node": node, "role": role_name(role) }))
    }

    /// `blob <hash>`: whether this host holds the blob, and the blake3 of its bytes.
    fn cmd_blob(&mut self, rest: &str) -> Result<Value> {
        let hash = rest.split_whitespace().next().context("blob <hash>")?;
        let board = self.board()?;
        let blobs = HostBlobs { root: self.library_root.clone() };
        let have = ref_sync::BlobStore::has(&blobs, &board, hash);
        let blake3 = if have {
            let path = ref_sync::BlobStore::path(&blobs, &board, hash);
            std::fs::read(path).ok().map(|bytes| blake3::hash(&bytes).to_hex().to_string())
        } else {
            None
        };
        Ok(json!({ "hash": hash, "have": have, "blake3": blake3 }))
    }

    /// `doc-hash`: blake3 of the board's items in id order (their JSON), so two devices can be compared.
    fn cmd_doc_hash(&mut self) -> Result<Value> {
        Ok(json!({ "hash": self.doc_hash()?, "items": self.item_ids().len() }))
    }

    fn doc_hash(&self) -> Result<String> {
        let board = self.core.board().context("no board open")?;
        let mut items = board.items();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        let mut hasher = blake3::Hasher::new();
        for item in items {
            hasher.update(serde_json::to_string(item)?.as_bytes());
            hasher.update(b"\n");
        }
        Ok(hasher.finalize().to_hex().to_string())
    }

    fn item_ids(&self) -> BTreeSet<String> {
        self.core.board().map(|b| b.items().iter().map(|n| n.id.clone()).collect()).unwrap_or_default()
    }

    fn cmd_approve(&mut self, rest: &str) -> Result<Value> {
        let mut parts = rest.split_whitespace();
        let node = parts.next().context("approve <node> [view|edit]")?.to_owned();
        let role = parts.next().map(parse_role).transpose()?.unwrap_or(self.opts.role);
        let board = self.board()?;
        let effects = access::approve(&mut self.core, &board, &node, role)?;
        self.run(effects);
        Ok(json!({ "node": node, "role": role_name(role) }))
    }

    fn with_node(&mut self, rest: &str, f: fn(&mut Core, &str, &str) -> Result<Vec<Effect>>) -> Result<Value> {
        let node = rest.split_whitespace().next().context("needs a node id")?.to_owned();
        let board = self.board()?;
        let effects = f(&mut self.core, &board, &node)?;
        self.run(effects);
        Ok(json!({ "node": node }))
    }

    /// `revoke <link id | guest link url>`.
    fn cmd_revoke(&mut self, rest: &str) -> Result<Value> {
        ensure!(!rest.is_empty(), "revoke <link id or url>");
        let id = match ref_core::sync::parse_board_link(rest) {
            Ok(link) => link.grant.map(|(id, _)| id).context("that link has no guest grant")?,
            Err(_) => rest.to_owned(),
        };
        let board = self.board()?;
        let effects = access::revoke_link(&mut self.core, &board, &id)?;
        self.run(effects);
        Ok(json!({ "link": id }))
    }

    /// `link [view|edit] [approval]`: another guest link.
    fn cmd_link(&mut self, rest: &str) -> Result<Value> {
        let mut role = self.opts.role;
        let mut approval = false;
        for word in rest.split_whitespace() {
            match word {
                "approval" => approval = true,
                other => role = parse_role(other)?,
            }
        }
        let url = self.make_link(role, approval)?;
        Ok(json!({ "url": url }))
    }

    /// Test aid: send a document update that moves an item, straight to the transport, bypassing the
    /// core's own refusal to edit. A host must drop it when this device may only view.
    fn cmd_forge_move(&mut self, rest: &str) -> Result<Value> {
        let (key, dx, dy) = parse_move(rest)?;
        let (id, _) = self.find_item(&key)?;
        let board_id = self.board()?;
        let board = self.core.board().context("no board open")?;
        let base = board.version();
        let mut copy = ref_core::doc::Board::from_snapshot(&board.snapshot()?, self.seed.rotate_left(17) ^ 0x5eed)?;
        let mut item = copy.get(&id).cloned().context("item vanished")?;
        item.x += dx as f64;
        item.y += dy as f64;
        copy.commit(ref_editor::Command::Put { items: vec![item] })?;
        let bytes = copy.updates_since(&base)?;
        let Sync::Running { handle, .. } = &self.sync else { bail!("sync is not running") };
        handle.send_doc(&board_id, bytes.clone());
        let keeper = self.forge_append(&board_id, bytes.clone());
        Ok(json!({ "id": id, "bytes": bytes.len(), "keeper": keeper }))
    }

    /// The persisted keep state of a board (`keep/<board>.json`).
    fn keep_file(&self, board: &str) -> Option<Value> {
        let bytes = std::fs::read(self.library_root.join("keep").join(format!("{board}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// `forge-move` on a kept board: the same update as a signed `Append`, built here because the core would not.
    fn forge_append(&self, board: &str, doc: Vec<u8>) -> bool {
        let Sync::Running { handle, .. } = &self.sync else { return false };
        if !keep::is_kept(&self.core, board) {
            return false;
        }
        let Some(file) = self.keep_file(board) else { return false };
        let Some(keep_id) = file.get("keep").and_then(|v| serde_json::from_value::<[u8; 16]>(v.clone()).ok()) else {
            return false;
        };
        let Some(keys) = file.get("keys").and_then(Value::as_object) else { return false };
        let Some((epoch, key)) = keys
            .iter()
            .filter_map(|(e, k)| Some((e.parse::<u32>().ok()?, serde_json::from_value::<[u8; 32]>(k.clone()).ok()?)))
            .max_by_key(|(e, _)| *e)
        else {
            return false;
        };
        let Ok(node) = ref_keep::decode_hex_exact::<32>(&self.node) else { return false };
        let name = self.opts.name.chars().take(ref_keep::MAX_PAYLOAD_NAME_CHARS).collect();
        let payload = ref_keep::entry::Payload { node, name, doc };
        let key_path = self.key_path.clone();
        let sign = move |b: &[u8]| ref_keep::decode_hex_exact::<64>(&ref_sync::sign_with_key_file(&key_path, b)?);
        let Ok(entry) = ref_keep::entry::seal_entry_with(&keep_id, ref_keep::entry::KIND_UPDATE, epoch, 0, node, &key, &payload, sign)
        else {
            return false;
        };
        let frame = ref_keep::wire::ToKeeper::Append { keep: keep_id, tag: FORGE_TAG, entry };
        let Ok(frame) = ref_keep::wire::encode(&frame) else { return false };
        handle.keeper_send(board, frame);
        true
    }

    /// `keep on|off`: turn keeping online on or off (owner devices); a refusal comes back as the error text.
    fn cmd_keep(&mut self, rest: &str) -> Result<Value> {
        let board = self.board()?;
        let effects = match rest {
            "on" => keep::turn_on(&mut self.core, &board)?,
            "off" => keep::turn_off(&mut self.core, &board)?,
            // As a deleted board takes its online copy down.
            "deleted" => keep::turn_off_deleted(&mut self.core, &board)?,
            _ => bail!("keep on|off"),
        };
        self.run(effects);
        Ok(json!({ "keep": rest }))
    }

    /// `keep-state`: status, the cursor, the epoch and the number of images this device uploaded.
    fn cmd_keep_state(&self) -> Result<Value> {
        let board = self.board()?;
        let status = match keep::status(&self.core, &board) {
            keep::KeepStatus::Off => "off".to_owned(),
            keep::KeepStatus::LanOnly => "lan-only".to_owned(),
            keep::KeepStatus::TurningOn => "turning-on".to_owned(),
            keep::KeepStatus::Kept => "kept".to_owned(),
            keep::KeepStatus::Behind => "behind".to_owned(),
            keep::KeepStatus::Pending => "pending".to_owned(),
            keep::KeepStatus::Problem(ref_keep::wire::REASON_SIGN_IN_NEEDED) => "sign-in-needed".to_owned(),
            keep::KeepStatus::Problem(code) => format!("problem:{code}"),
        };
        let file = self.keep_file(&board);
        let after = file.as_ref().and_then(|f| f.get("after")).and_then(Value::as_u64).unwrap_or(0);
        let epoch = file
            .as_ref()
            .and_then(|f| f.get("keys")?.as_object())
            .and_then(|k| k.keys().filter_map(|e| e.parse::<u32>().ok()).max())
            .unwrap_or(0);
        let images = file.as_ref().and_then(|f| f.get("uploaded")?.as_object()).map_or(0, |m| m.len());
        Ok(json!({ "status": status, "kept": keep::is_kept(&self.core, &board), "after": after, "epoch": epoch, "images": images,
            "ms": self.trace.ms(), "trace": self.trace.lines }))
    }

    // ------------------------------------------------------------ state

    fn record(&self, board: &str) -> Option<SignedAccess> {
        let bytes = std::fs::read(self.library_root.join("access").join(format!("{board}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Members, guests, links and peers as the core and the transport see them, plus the board's items.
    pub fn state(&self) -> Value {
        let board_id = self.core.board_id().unwrap_or_default().to_owned();
        let record = (!board_id.is_empty()).then(|| self.record(&board_id)).flatten();
        let (members, guests, links) = record.map_or_else(
            || (json!([]), json!([]), json!([])),
            |r| {
                let links: Vec<Value> = r.body.links.iter().map(|l| json!({
                    "id": l.id, "role": l.role, "approval": l.approval, "revoked": l.revoked, "uses": l.uses,
                })).collect();
                (json!(r.body.members), json!(r.body.guests), json!(links))
            },
        );
        let blobs = HostBlobs { root: self.library_root.clone() };
        let (mut items, mut assets, mut have) = (Vec::new(), BTreeSet::new(), 0);
        if let Some(board) = self.core.board() {
            for n in board.items() {
                items.push(json!({
                    "id": n.id, "name": n.name, "kind": n.kind, "x": n.x, "y": n.y, "width": n.width, "height": n.height,
                    "box": [n.x, n.y, n.width, n.height], "rotation": n.rotation, "text": n.text, "asset": n.asset, "fill": n.fill, "fontSize": n.font_size,
                }));
                if let Some(hash) = &n.asset {
                    assets.insert(hash.clone());
                }
            }
            have = assets.iter().filter(|h| ref_sync::BlobStore::has(&blobs, &board_id, h)).count();
        }
        let peers: Vec<Value> = self.peers.iter().map(|(node, name)| json!({
            "node": node, "name": name, "path": self.peer_paths.get(node).map(|path| path.as_str()),
        })).collect();
        #[cfg(debug_assertions)]
        let rtc = match &self.sync {
            Sync::Running { handle, .. } => handle.webrtc_bytes().map(|(sent, recv)| json!({ "sentBytes": sent, "recvBytes": recv })),
            _ => None,
        };
        #[cfg(not(debug_assertions))]
        let rtc: Option<Value> = None;
        json!({
            "type": "state",
            "node": self.node,
            "board": board_id,
            "title": self.core.board().map(|b| b.title().to_owned()),
            "hasBoard": self.core.board().is_some(),
            "waiting": self.core.waiting_for_access(),
            "readOnly": ref_core::sync::read_only(&self.core),
            "syncRunning": matches!(self.sync, Sync::Running { .. }),
            "members": members,
            "guests": guests,
            "links": links,
            "peers": peers,
            "webrtc": rtc,
            "seen": self.seen,
            "items": items,
            "docHash": self.doc_hash().ok(),
            "blobs": { "have": have, "total": assets.len() },
        })
    }
}

fn parse_move(rest: &str) -> Result<(String, i64, i64)> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    ensure!(words.len() >= 3, "usage: <name> <dx> <dy>");
    let n = words.len();
    let num = |s: &str| -> Result<i64> {
        let v: f64 = s.parse().with_context(|| format!("{s:?} is not a number"))?;
        ensure!(v.is_finite() && v.abs() <= 1e7, "{s:?} is out of range");
        Ok(v.round() as i64)
    };
    Ok((words[..n - 2].join(" "), num(words[n - 2])?, num(words[n - 1])?))
}

/// A distinct muted colour per fixture plate, so every plate is its own blob.
fn plate_color(index: usize) -> [u8; 3] {
    let i = index as u8;
    [40 + i.wrapping_mul(23), 70 + i.wrapping_mul(17) % 120, 160 - i.wrapping_mul(11) % 100]
}

/// An uncompressed (stored deflate) RGB PNG of one colour.
fn solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 { crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 }; }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut raw = Vec::new();
    for _ in 0..height {
        raw.push(0);
        for _ in 0..width { raw.extend_from_slice(&rgb); }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(0xFFFF).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let len = block.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw { a = (a + u32::from(byte)) % 65_521; b = (b + a) % 65_521; }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn image_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_arguments_allow_names_with_spaces() {
        assert_eq!(parse_move("Concept BG 40 -12").unwrap(), ("Concept BG".into(), 40, -12));
        assert_eq!(parse_move("a 1.6 0").unwrap(), ("a".into(), 2, 0));
        assert!(parse_move("a 1").is_err());
        assert!(parse_move("a x 1").is_err());
        assert!(parse_move("a NaN 1").is_err());
    }

    #[test]
    fn fixture_plates_are_valid_distinct_pngs() {
        let png = solid_png(17, 22, plate_color(3));
        assert_eq!(ref_core::library::sniff_mime_and_dims(&png), ("image/png".into(), 17., 22.));
        if let Ok(path) = std::env::var("MIREF_HOST_PNG_OUT") { std::fs::write(path, &png).unwrap(); }
        let colors: std::collections::BTreeSet<_> = (0..fixtures::ART.len()).map(plate_color).collect();
        assert_eq!(colors.len(), fixtures::ART.len());
    }

    #[test]
    fn roles_parse() {
        assert_eq!(parse_role("view").unwrap(), Role::Viewer);
        assert_eq!(parse_role("comment").unwrap(), Role::Commenter);
        assert_eq!(parse_role("commenter").unwrap(), Role::Commenter);
        assert_eq!(parse_role("edit").unwrap(), Role::Editor);
        assert!(parse_role("owner").is_err());
    }
}
