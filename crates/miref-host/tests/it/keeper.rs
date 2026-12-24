//! Board keeper with real processes (plan K8): a local `iroh-relay --dev`, one `miref-keeper serve` on a
//! temporary folder, and `miref-host` processes started with `--keeper`.
//!
//! Needs `iroh-relay` (see `two_hosts.rs`) and the `miref-keeper` binary next to this test's build
//! (`target/debug/miref-keeper`) or in `$MIREF_KEEPER_BIN`. `bash crates/miref-host/tests/run.sh` builds both.
//!
//! Every host runs with `MIREF_MESH_NATIVE=0`, so guests never connect to each other: with the owner
//! stopped, an edit can only pass through the keeper.
use serde_json::Value;
use std::io::{BufRead, BufReader, Read as _, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const NATIVE_OFF: &[(&str, &str)] = &[("MIREF_MESH_NATIVE", "0")];

// ------------------------------------------------------------------ binaries

pub(crate) fn relay_binary() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = std::env::var_os("IROH_RELAY") {
        candidates.push(PathBuf::from(p));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join("iroh-relay")));
    }
    candidates.push(target_dir().join("tools/bin/iroh-relay"));
    candidates.push(PathBuf::from("/tmp/miref-web-arch/relay/bin/iroh-relay"));
    candidates.into_iter().find(|p| p.is_file())
}

pub(crate) fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
}

/// `miref-keeper` from `$MIREF_KEEPER_BIN`, else in a folder above this test binary (`<target>/debug`).
pub(crate) fn keeper_binary() -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(p) = std::env::var_os("MIREF_KEEPER_BIN") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().skip(1).map(|d| d.join("miref-keeper")));
    }
    candidates.push(target_dir().join("debug/miref-keeper"));
    candidates.into_iter().find(|p| p.is_file()).unwrap_or_else(|| {
        panic!("miref-keeper not found. Run `bash crates/miref-host/tests/run.sh`, or `cargo build -p miref-keeper`.")
    })
}

// ------------------------------------------------------------------ host process

pub(crate) struct Proc {
    pub(crate) child: Child,
    pub(crate) stdin: ChildStdin,
    pub(crate) lines: Receiver<Value>,
    pub(crate) name: &'static str,
}

impl Proc {
    pub(crate) fn spawn(name: &'static str, args: &[&str]) -> Self {
        let bin = Path::new(env!("CARGO_BIN_EXE_miref-host"));
        let mut child = Command::new(bin)
            .args(args)
            .env_remove("MIREF_MESH")
            .env_remove("MIREF_KEEPER")
            .envs(NATIVE_OFF.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| panic!("start {name}: {e}"));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                match serde_json::from_str::<Value>(&line) {
                    Ok(v) => {
                        if tx.send(v).is_err() {
                            break;
                        }
                    }
                    Err(_) => eprintln!("[{name}] non-JSON line: {line}"),
                }
            }
        });
        Self { child, stdin, lines, name }
    }

    pub(crate) fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").expect("write to host");
        self.stdin.flush().unwrap();
    }

    /// Next line matching `f` within `secs`; panics with the last lines seen otherwise.
    pub(crate) fn wait<T>(&mut self, secs: u64, what: &str, mut f: impl FnMut(&Value) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(secs);
        let mut seen = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(v) => {
                    if v["type"] == "fatal" {
                        panic!("[{}] fatal: {v}", self.name);
                    }
                    if let Some(t) = f(&v) {
                        return t;
                    }
                    seen.push(v.to_string().chars().take(300).collect::<String>());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!("[{}] exited while waiting for {what}", self.name),
            }
        }
        let tail = seen.iter().rev().take(8).rev().cloned().collect::<Vec<_>>().join("\n");
        panic!("[{}] timed out waiting for {what}; last lines:\n{tail}", self.name);
    }

    /// The reply to `cmd`, ok or not.
    pub(crate) fn try_reply(&mut self, cmd: &str) -> Value {
        self.send(cmd);
        let name = cmd.split_whitespace().next().unwrap().to_owned();
        self.wait(20, &format!("reply to {cmd}"), |v| (v["type"] == "reply" && v["cmd"] == name).then(|| v.clone()))
    }

    pub(crate) fn reply(&mut self, cmd: &str) -> Value {
        let reply = self.try_reply(cmd);
        assert_eq!(reply["ok"], true, "[{}] {cmd} failed: {reply}", self.name);
        reply
    }

    pub(crate) fn ready(&mut self) -> String {
        self.wait(60, "ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()))
    }

    pub(crate) fn state(&mut self) -> Value {
        self.send("state");
        self.wait(20, "state", |v| (v["type"] == "state").then(|| v.clone()))
    }

    /// Poll `state` until `f` holds or `secs` pass.
    pub(crate) fn state_until(&mut self, secs: u64, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            let state = self.state();
            if f(&state) {
                return state;
            }
            assert!(Instant::now() < end, "[{}] {what} not reached in {secs} s; state: {state}", self.name);
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Poll `keep-state` until `f` holds or `secs` pass.
    pub(crate) fn keep_until(&mut self, secs: u64, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            let keep = self.try_reply("keep-state");
            if f(&keep) {
                return keep;
            }
            assert!(Instant::now() < end, "[{}] {what} not reached in {secs} s; keep-state: {keep}", self.name);
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Wait until the keeper holds everything this device has.
    pub(crate) fn wait_kept(&mut self, what: &str) -> Value {
        self.keep_until(60, what, |k| k["status"] == "kept")
    }

    /// A board that is open, not waiting for access, with `f` true.
    pub(crate) fn board_until(&mut self, secs: u64, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        self.state_until(secs, what, |s| s["hasBoard"] == true && s["waiting"] == false && f(s))
    }

    pub(crate) fn quit(mut self) {
        let _ = writeln!(self.stdin, "quit");
        let _ = self.stdin.flush();
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ------------------------------------------------------------------ relay and keeper

pub(crate) struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub(crate) fn start_relay(dir: &Path) -> (Killed, String) {
    let bin = relay_binary().unwrap_or_else(|| {
        panic!("iroh-relay not found. Run `bash crates/miref-host/tests/run.sh`, or point IROH_RELAY at the binary.")
    });
    let port = free_port();
    let config = dir.join("relay.toml");
    std::fs::write(&config, format!("http_bind_addr = \"127.0.0.1:{port}\"\nenable_metrics = false\n")).unwrap();
    let child = Command::new(bin)
        .arg("--dev")
        .arg("-c")
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start iroh-relay");
    let relay = Killed(child);
    let end = Instant::now() + Duration::from_secs(15);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < end, "iroh-relay did not listen on {port}");
        std::thread::sleep(Duration::from_millis(100));
    }
    (relay, format!("http://127.0.0.1:{port}"))
}

/// One `miref-keeper serve` process; `restart` keeps its folder and key, so its address stays.
pub(crate) struct Keeper {
    pub(crate) process: Option<Killed>,
    pub(crate) data: PathBuf,
    pub(crate) key: PathBuf,
    pub(crate) limits: PathBuf,
    pub(crate) relay: String,
    pub(crate) metrics: u16,
    pub(crate) addr: String,
    /// Extra `serve` arguments (`--accounts required ..`).
    pub(crate) args: Vec<String>,
}

impl Keeper {
    pub(crate) fn start(dir: &Path, relay: &str) -> Self {
        let limits = dir.join("limits.json");
        // The test machine may have less free disk than the default floor of 20 GiB.
        std::fs::write(&limits, r#"{ "min_disk_free_bytes": 0 }"#).unwrap();
        let mut keeper = Self {
            process: None,
            data: dir.join("data"),
            key: dir.join("keeper.key"),
            limits,
            relay: relay.to_owned(),
            metrics: free_port(),
            addr: String::new(),
            args: Vec::new(),
        };
        keeper.restart();
        keeper
    }

    /// Start the process (again): read its node id and address from stdout.
    pub(crate) fn restart(&mut self) {
        self.kill();
        let mut child = Command::new(keeper_binary())
            .args(["serve", "--data"])
            .arg(&self.data)
            .arg("--key")
            .arg(&self.key)
            .args(["--relay", &self.relay, "--metrics", &format!("127.0.0.1:{}", self.metrics)])
            .arg("--limits")
            .arg(&self.limits)
            .args(&self.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start miref-keeper");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (mut node, mut addr) = (String::new(), String::new());
        out.read_line(&mut node).unwrap();
        out.read_line(&mut addr).unwrap();
        assert!(addr.trim().starts_with(node.trim()) && addr.contains('@'), "keeper address: {node:?} {addr:?}");
        self.addr = addr.trim().to_owned();
        self.process = Some(Killed(child));
    }

    /// Start again with these extra `serve` arguments (same folder, key and address).
    pub(crate) fn restart_with(&mut self, args: &[&str]) {
        self.args = args.iter().map(|a| a.to_string()).collect();
        self.restart();
    }

    /// SIGKILL, no clean shutdown.
    pub(crate) fn kill(&mut self) {
        self.process = None;
    }

    /// `miref-keeper ls` on the folder.
    pub(crate) fn ls(&self) -> String {
        let out = Command::new(keeper_binary()).arg("ls").arg("--data").arg(&self.data).output().expect("miref-keeper ls");
        assert!(out.status.success(), "ls failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// The highest keep record revision `ls` shows (0 without a board).
    pub(crate) fn rev(&self) -> u64 {
        self.ls()
            .split_whitespace()
            .filter_map(|f| f.strip_prefix("rev=")?.parse().ok())
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn metric(&self, name: &str) -> u64 {
        let mut stream = TcpStream::connect(("127.0.0.1", self.metrics)).expect("metrics port");
        write!(stream, "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        body.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
            .unwrap_or_else(|| panic!("no metric {name} in:\n{body}"))
    }
}

/// A test folder with a relay and a keeper.
pub(crate) struct World {
    pub(crate) dir: PathBuf,
    pub(crate) relay: String,
    pub(crate) keeper: Keeper,
    pub(crate) _relay: Killed,
}

impl World {
    pub(crate) fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() % 1_000_000_000;
        let dir = std::env::temp_dir().join(format!("miref-keeper-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("keeper")).unwrap();
        let (relay_proc, relay) = start_relay(&dir);
        let keeper = Keeper::start(&dir.join("keeper"), &relay);
        Self { dir, relay, keeper, _relay: relay_proc }
    }

    /// `miref-host --data <dir>/<data> --relay .. --keeper <keeper> --name <name> ..extra`.
    pub(crate) fn host(&self, name: &'static str, data: &str, extra: &[&str]) -> Proc {
        self.host_with_keeper(name, data, &self.keeper.addr.clone(), extra)
    }

    pub(crate) fn host_with_keeper(&self, name: &'static str, data: &str, keeper: &str, extra: &[&str]) -> Proc {
        let data = self.dir.join(data);
        let mut args = vec!["--data", data.to_str().unwrap(), "--relay", &self.relay, "--keeper", keeper, "--name", name];
        args.extend_from_slice(extra);
        Proc::spawn(name, &args)
    }

    /// The owner (data folder `owner`) with a kept board.
    pub(crate) fn kept_owner(&self, extra: &[&str]) -> Proc {
        let mut args = vec!["--role", "edit"];
        args.extend_from_slice(extra);
        let mut owner = self.host("owner", "owner", &args);
        owner.ready();
        owner.wait(30, "first guest link", |v| (v["type"] == "link").then_some(()));
        owner.reply("keep on");
        owner.wait_kept("keep on acknowledged");
        owner
    }

    /// Wait until the owner uploaded every image of the board (spec 11).
    pub(crate) fn wait_images(owner: &mut Proc) {
        let total = owner.state()["blobs"]["total"].as_u64().unwrap();
        assert!(total > 0, "the fixture board has images");
        owner.keep_until(60, "every image on the keeper", |k| k["status"] == "kept" && k["images"].as_u64() >= Some(total));
    }

    /// A new link of the owner, once the keeper stored the keep record that lists it. The owner's status
    /// stays "kept" while that record is on its way, so the keeper's revision is the signal.
    pub(crate) fn link(&self, owner: &mut Proc, kind: &str) -> String {
        let rev = self.keeper.rev();
        let url = owner.reply(&format!("link {kind}"))["url"].as_str().unwrap().to_owned();
        let end = Instant::now() + Duration::from_secs(30);
        while self.keeper.rev() <= rev {
            if Instant::now() > end {
                let k = owner.try_reply("keep-state");
                panic!("the keeper never got a keep record with the new link: {} owner: {k}", self.keeper.ls());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        url
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.keeper.kill();
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

// ------------------------------------------------------------------ helpers

pub(crate) fn item<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    state["items"].as_array().unwrap().iter().find(|i| i["id"] == id || i["name"] == id)
}

pub(crate) fn has_item(state: &Value, id: &str) -> bool {
    item(state, id).is_some()
}

pub(crate) fn pos(state: &Value, id: &str) -> (f64, f64) {
    let i = item(state, id).unwrap_or_else(|| panic!("no item {id} in {state}"));
    (i["x"].as_f64().unwrap(), i["y"].as_f64().unwrap())
}

pub(crate) fn hash(state: &Value) -> String {
    state["docHash"].as_str().unwrap().to_owned()
}

pub(crate) fn edit_guest_ready(s: &Value) -> bool {
    s["readOnly"] == false && s["items"].as_array().is_some_and(|i| !i.is_empty())
}

/// A PNG (1x1) with `marker` in a tEXt chunk.
pub(crate) fn png_with_marker(marker: &[u8]) -> Vec<u8> {
    pub(crate) fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    pub(crate) fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
    let mut text = b"Comment\0".to_vec();
    text.extend_from_slice(marker);
    chunk(&mut png, b"tEXt", &text);
    // zlib, one stored block: filter byte 0 + one RGB pixel.
    let raw = [0u8, 200, 40, 90];
    let mut z = vec![0x78, 0x01, 1, raw.len() as u8, 0, !(raw.len() as u8), 0xff];
    z.extend_from_slice(&raw);
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    png
}

/// Every file under `dir` whose bytes contain `needle`.
pub(crate) fn files_with(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap().map_while(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path)
                && bytes.windows(needle.len()).any(|w| w == needle)
            {
                found.push(path);
            }
        }
    }
    found
}

// ------------------------------------------------------------------ tests

#[test]
fn a_guest_opens_a_kept_board_with_the_owner_stopped() {
    let w = World::new("open");
    let mut owner = w.kept_owner(&[]);
    World::wait_images(&mut owner);
    let note = owner.reply("note kept while the owner is away")["id"].as_str().unwrap().to_owned();
    owner.wait_kept("note acknowledged");
    let link = w.link(&mut owner, "edit");
    let st = owner.state();
    let (doc, total) = (hash(&st), st["blobs"]["total"].as_u64().unwrap());
    let asset = st["items"].as_array().unwrap().iter().find_map(|i| i["asset"].as_str()).unwrap().to_owned();
    let blake3 = owner.reply(&format!("blob {asset}"))["blake3"].clone();
    owner.quit();

    let mut guest = w.host("guest", "guest", &["--join", &link]);
    guest.ready();
    let st = guest.board_until(60, "the kept board on the guest", |s| s["docHash"] == doc.as_str());
    assert!(has_item(&st, &note) && st["readOnly"] == false, "{st}");
    guest.state_until(60, "every image on the guest", |s| s["blobs"]["have"] == total);
    assert_eq!(guest.reply(&format!("blob {asset}"))["blake3"], blake3, "the image bytes arrive unchanged");
    guest.quit();
}

#[test]
fn two_guests_edit_and_the_owner_gets_it_back() {
    let w = World::new("edit");
    let mut owner = w.kept_owner(&[]);
    let link = w.link(&mut owner, "edit");
    owner.quit();

    // Both guests are first-time link guests: the board must be visible and writable from the keeper alone.
    let mut a = w.host("guest-a", "guest-a", &["--join", &link]);
    let mut b = w.host("guest-b", "guest-b", &["--join", &link]);
    a.ready();
    b.ready();
    a.board_until(60, "A has the board, writable", edit_guest_ready);
    b.board_until(60, "B has the board, writable", edit_guest_ready);

    let note = a.reply("note from guest A")["id"].as_str().unwrap().to_owned();
    let moved = b.reply("move page-1 30 20");
    let after = (moved["x"].as_f64().unwrap(), moved["y"].as_f64().unwrap());
    let sa = a.state_until(30, "A gets B's move", |s| pos(s, "page-1") == after);
    b.state_until(30, "B gets A's note and A's hash", |s| has_item(s, &note) && s["docHash"] == sa["docHash"]);
    // Many small appends, as two users typing for a while: the owner replays them all when it comes back.
    // Each note waits until the keeper has it, so every one is its own entry.
    let mut last = String::new();
    for i in 0..12 {
        let g = if i % 2 == 0 { &mut a } else { &mut b };
        last = g.reply(&format!("note away {i}"))["id"].as_str().unwrap().to_owned();
        g.wait_kept("the note is on the keeper");
    }
    let doc = hash(&a.state_until(30, "A has B's last note", |s| has_item(s, &last)));
    b.state_until(30, "B has A's hash", |s| s["docHash"] == doc.as_str());
    b.wait_kept("every edit on the keeper");

    // The owner comes back with the same folder: within 5 s of its start it has every edit (plan Q2 step 5).
    let t = Instant::now();
    let mut owner = w.host("owner", "owner", &[]);
    owner.ready();
    ms_since(t, &mut owner, 5, "the owner gets the guests' edits", |s| s["docHash"] == doc.as_str());

    // The reverse: the owner edits while the keeper is unreachable for it, then comes back.
    owner.quit();
    let wrong = {
        // A real keeper id that nobody serves: a second keeper, started and stopped.
        let d = w.dir.join("other-keeper");
        std::fs::create_dir_all(&d).unwrap();
        let mut other = Keeper::start(&d, &w.relay);
        other.kill();
        other.addr.clone()
    };
    let mut owner = w.host_with_keeper("owner", "owner", &wrong, &[]);
    let owner_node = owner.ready();
    let late = owner.reply("note from the owner offline")["id"].as_str().unwrap().to_owned();
    let k = owner.try_reply("keep-state");
    assert_ne!(k["status"], "kept", "the keeper cannot have the note yet: {k}");
    owner.quit();
    let t = Instant::now();
    let mut owner = w.host("owner", "owner", &[]);
    owner.ready();
    ms_since(t, &mut a, 5, "A gets the owner's note", |s| has_item(s, &late));
    ms_since(t, &mut b, 5, "B gets the owner's note", |s| has_item(s, &late));
    owner.wait_kept("the owner's offline note reaches the keeper");
    let doc = hash(&owner.state());
    let sa = a.state_until(30, "A has the owner's hash", |s| s["docHash"] == doc.as_str());
    let sb = b.state_until(30, "B has the owner's hash", |s| s["docHash"] == doc.as_str());
    for s in [&sa, &sb] {
        let peers = s["peers"].as_array().unwrap();
        // Where the network lets devices find each other nearby, they connect that way too: that is not a failure.
        assert!(!peers.iter().any(|p| p["node"] == owner_node.as_str() && p["path"] != "lan"), "the note came from the owner, not the keeper: {s}");
    }
    assert_eq!((hash(&sa), hash(&sb)), (doc.clone(), doc));
    owner.quit();
    a.quit();
    b.quit();
}

#[test]
fn a_view_link_cannot_write() {
    let w = World::new("view");
    let mut owner = w.kept_owner(&[]);
    let view = w.link(&mut owner, "view");
    let edit = w.link(&mut owner, "edit");
    owner.quit();

    let mut e = w.host("guest-edit", "guest-edit", &["--join", &edit]);
    let mut v = w.host("guest-view", "guest-view", &["--join", &view]);
    e.ready();
    v.ready();
    let se = e.board_until(60, "edit guest has the board", edit_guest_ready);
    let sv = v.board_until(60, "view guest has the board", |s| s["docHash"] == se["docHash"]);
    assert_eq!(sv["readOnly"], true, "{sv}");
    let (doc, start) = (hash(&se), pos(&se, "page-1"));

    let forged = v.reply("forge-move page-1 999 999");
    assert_eq!(forged["keeper"], true, "the forged entry was sent to the keeper: {forged}");
    // A later edit passes the keeper to the viewer, so the forged frame before it has been handled.
    let note = e.reply("note after the forged move")["id"].as_str().unwrap().to_owned();
    v.state_until(30, "viewer gets the edit guest's note", |s| has_item(s, &note));
    let se = e.state();
    assert_eq!(pos(&se, "page-1"), start, "the edit guest never sees the forged move");
    assert_ne!(hash(&se), doc, "the note changed the edit guest's board");

    // The keeper's copy has the note and not the move.
    let mut fresh = w.host("guest-fresh", "guest-fresh", &["--join", &edit]);
    fresh.ready();
    let sf = fresh.board_until(60, "a new guest gets the keeper's copy", |s| has_item(s, &note));
    assert_eq!(pos(&sf, "page-1"), start, "the keeper did not store the forged move");
    assert_eq!(hash(&sf), hash(&se));
    fresh.quit();
    e.quit();
    v.quit();
}

#[test]
fn a_removed_guest_loses_the_online_copy() {
    let w = World::new("remove");
    let mut owner = w.kept_owner(&[]);
    let link = w.link(&mut owner, "edit");
    let mut a = w.host("guest-a", "guest-a", &["--join", &link]);
    let mut b = w.host("guest-b", "guest-b", &["--join", &link]);
    let a_node = a.ready();
    let b_node = b.ready();
    a.board_until(60, "A has the board", edit_guest_ready);
    b.board_until(60, "B has the board", edit_guest_ready);
    owner.state_until(45, "both guests admitted", |s| {
        let g = s["guests"].as_array().unwrap();
        [&a_node, &b_node].iter().all(|n| g.iter().any(|x| x["node"] == n.as_str()))
    });
    let epoch = owner.wait_kept("the keep record lists both guests")["epoch"].as_u64().unwrap();
    b.keep_until(60, "B uses the online copy", |k| k["status"] == "kept");
    // B goes offline, so the only way left for it to get new edits is the keeper.
    b.quit();

    let before = a.reply("note just before the removal")["id"].as_str().unwrap().to_owned();
    owner.reply(&format!("remove-guest {b_node}"));
    owner.keep_until(60, "the re-seal", |k| k["epoch"].as_u64() == Some(epoch + 1) && k["status"] == "kept");
    let after = a.reply("note after the removal")["id"].as_str().unwrap().to_owned();
    owner.state_until(30, "both notes on the owner", |s| has_item(s, &before) && has_item(s, &after));
    a.keep_until(60, "A in the new epoch with both notes kept", |k| {
        k["epoch"].as_u64() == Some(epoch + 1) && k["status"] == "kept"
    });
    owner.quit();

    // Owner stopped: the removed guest has only the keeper, and the keeper refuses it.
    let mut b = w.host("guest-b", "guest-b", &[]);
    b.ready();
    let k = b.keep_until(60, "the keeper refuses the removed guest", |k| {
        k["status"].as_str().is_some_and(|s| s.starts_with("problem"))
    });
    let sb = b.state();
    assert!(!has_item(&sb, &before) && !has_item(&sb, &after), "the removed guest got a note: {k} {sb}");
    b.quit();
    a.quit();
}

#[test]
fn the_keeper_folder_holds_no_plaintext() {
    let w = World::new("plain");
    let marker_text = "keeper-marker-text-7f3a91c2";
    let marker_bytes: Vec<u8> = (0..24u8).map(|i| i.wrapping_mul(37).wrapping_add(0xa5)).collect();
    let images = w.dir.join("images");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::write(images.join("marker.png"), png_with_marker(&marker_bytes)).unwrap();

    let mut owner = w.kept_owner(&["--images", images.to_str().unwrap()]);
    World::wait_images(&mut owner);
    owner.reply(&format!("note {marker_text}"));
    owner.wait_kept("the marker note acknowledged");
    let st = owner.state();
    let asset = item(&st, "marker.png").and_then(|i| i["asset"].as_str()).unwrap_or_else(|| panic!("no marker image: {st}"));
    let asset = asset.to_owned();
    owner.quit();

    let folder = &w.keeper.data;
    let mut needles: Vec<(&str, Vec<u8>)> = vec![
        ("marker text", marker_text.as_bytes().to_vec()),
        ("marker bytes", marker_bytes.clone()),
        ("image hash in hex", asset.as_bytes().to_vec()),
    ];
    let hex = asset.rsplit(':').next().unwrap();
    if hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        let raw: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        needles.push(("image hash raw", raw));
    }
    assert!(!w.keeper.ls().trim().is_empty(), "the keeper holds the board");
    for (what, needle) in &needles {
        let found = files_with(folder, needle);
        assert!(found.is_empty(), "{what} found in the keeper's folder: {found:?}");
    }
}

#[test]
fn the_keeper_restarts_without_losing_acknowledged_edits() {
    let mut w = World::new("restart");
    let mut owner = w.kept_owner(&[]);
    let link = w.link(&mut owner, "edit");
    let note = owner.reply("note acknowledged before the crash")["id"].as_str().unwrap().to_owned();
    owner.wait_kept("note acknowledged");
    w.keeper.kill();
    owner.quit();
    w.keeper.restart();

    let mut guest = w.host("guest", "guest", &["--join", &link]);
    guest.ready();
    guest.board_until(60, "the note after the keeper restart", |s| has_item(s, &note));
    guest.quit();
}

#[test]
fn a_link_that_needs_approval_waits() {
    let w = World::new("approval");
    let mut owner = w.kept_owner(&[]);
    let link = w.link(&mut owner, "edit approval");
    owner.quit();

    let refused = "miref_keeper_refusals_total{reason=\"not_allowed\"}";
    let before = w.keeper.metric(refused);
    let mut guest = w.host("guest", "guest", &["--join", &link]);
    guest.ready();
    guest.state_until(30, "the guest waits", |s| s["waiting"] == true);
    // With no owner answering, the guest tries the keeper with its link, which the keep record does not list.
    let end = Instant::now() + Duration::from_secs(30);
    while w.keeper.metric(refused) <= before {
        assert!(Instant::now() < end, "the keeper never refused the approval link");
        std::thread::sleep(Duration::from_millis(100));
    }
    let s = guest.state();
    assert!(s["waiting"] == true && s["items"].as_array().unwrap().is_empty(), "the guest got the board: {s}");
    guest.quit();
}

#[test]
fn a_lan_only_host_never_contacts_the_keeper() {
    let w = World::new("lan");
    let mut host = w.host("lan-owner", "lan-owner", &["--lan-only", "--role", "edit"]);
    host.ready();
    let refused = host.try_reply("keep on");
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(refused["message"].as_str().unwrap().contains("Turn on Internet"), "LAN-only text: {refused}");
    for i in 0..3 {
        host.reply(&format!("note LAN-only note {i}"));
    }
    host.quit();
    assert_eq!(w.keeper.metric("miref_keeper_connections_accepted_total"), 0);
    assert_eq!(w.keeper.ls().trim(), "", "the keeper lists no board");
}

/// Milliseconds until `f` holds on `p`, polling `state` without a pause.
fn ms_until(p: &mut Proc, secs: u64, what: &str, f: impl Fn(&Value) -> bool) -> u64 {
    ms_since(Instant::now(), p, secs, what, f)
}

/// Milliseconds from `t` until `f` holds on `p`.
fn ms_since(t: Instant, p: &mut Proc, secs: u64, what: &str, f: impl Fn(&Value) -> bool) -> u64 {
    let end = t + Duration::from_secs(secs);
    loop {
        let st = p.state();
        if f(&st) {
            return t.elapsed().as_millis() as u64;
        }
        assert!(Instant::now() < end, "[{}] {what} not reached in {secs} s", p.name);
    }
}

fn percentiles(mut ms: Vec<u64>) -> String {
    ms.sort_unstable();
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
    format!("p50 {} ms, p95 {} ms, max {} ms (n={})", at(0.5), at(0.95), ms[ms.len() - 1], ms.len())
}

/// A measurement, not a check (plan Q2 numbers, locally). Run it alone:
/// `MIREF_HOST_TICK_MS=1000 cargo test -p miref-host --test it -- --ignored --nocapture keeper::latency`
/// (1000 acts like the web app's 1 Hz tick; the host's own tick is 150 ms).
#[test]
#[ignore]
fn latency_through_the_keeper() {
    let w = World::new("latency");
    let mut owner = w.kept_owner(&[]);
    let link = w.link(&mut owner, "edit");
    owner.quit();

    let opened = |s: &Value| s["hasBoard"] == true && s["waiting"] == false && edit_guest_ready(s);
    let t = Instant::now();
    let mut a = w.host("guest-a", "guest-a", &["--join", &link]);
    a.ready();
    let open_a = ms_since(t, &mut a, 60, "A has the board", opened);
    let t = Instant::now();
    let mut b = w.host("guest-b", "guest-b", &["--join", &link]);
    b.ready();
    let open_b = ms_since(t, &mut b, 60, "B has the board", opened);
    println!("first open with the owner stopped (from process start): A {open_a} ms, B {open_b} ms");

    let mut ms = Vec::new();
    for i in 0..20u64 {
        // Spread the edits over the tick phase.
        std::thread::sleep(Duration::from_millis((i * 137) % 1000));
        let id = a.reply(&format!("note n{i}"))["id"].as_str().unwrap().to_owned();
        ms.push(ms_until(&mut b, 30, "B gets A's note", |s| has_item(s, &id)));
    }
    println!("guest to guest through the keeper: {}", percentiles(ms));

    let doc = hash(&a.state_until(30, "A and B agree", |_| true));
    b.state_until(30, "B has A's last hash", |s| s["docHash"] == doc.as_str());
    b.quit();
    let t = Instant::now();
    let mut b = w.host("guest-b", "guest-b", &[]);
    b.ready();
    let reopen = ms_since(t, &mut b, 60, "B reopens the kept board", opened);
    println!("reopen with the owner stopped (from process start): {reopen} ms");

    let mut owner = w.host("owner", "owner", &[]);
    owner.ready();
    owner.state_until(30, "the owner catches up", |s| s["docHash"] == doc.as_str());
    a.state_until(30, "A sees the owner live", |s| s["peers"].as_array().is_some_and(|p| !p.is_empty()));
    let mut ms = Vec::new();
    for i in 0..20u64 {
        std::thread::sleep(Duration::from_millis((i * 137) % 1000));
        let id = a.reply(&format!("note live{i}"))["id"].as_str().unwrap().to_owned();
        ms.push(ms_until(&mut owner, 30, "the owner gets A's note", |s| has_item(s, &id)));
    }
    println!("guest to owner, owner online: {}", percentiles(ms));
    owner.quit();
    a.quit();
    b.quit();

    // The same with no keeper at all.
    let plain = |name: &'static str, data: &str, extra: &[&str]| {
        let data = w.dir.join(data);
        let mut args = vec!["--data", data.to_str().unwrap(), "--relay", &w.relay, "--name", name];
        args.extend_from_slice(extra);
        Proc::spawn(name, &args)
    };
    let mut owner = plain("plain-owner", "plain-owner", &["--role", "edit"]);
    owner.ready();
    let link =
        owner.wait(30, "first guest link", |v| (v["type"] == "link").then(|| v["url"].as_str().unwrap().to_owned()));
    let mut a = plain("plain-guest", "plain-guest", &["--join", &link]);
    a.ready();
    a.board_until(60, "the guest has the board", |s| {
        edit_guest_ready(s) && s["peers"].as_array().is_some_and(|p| !p.is_empty())
    });
    // As many items as the kept board has by now, so `state` polls cost the same.
    let mut last = String::new();
    for i in 0..40 {
        last = owner.reply(&format!("note pad{i}"))["id"].as_str().unwrap().to_owned();
    }
    a.state_until(30, "the guest has the padding", |s| has_item(s, &last));
    let mut ms = Vec::new();
    for i in 0..20u64 {
        std::thread::sleep(Duration::from_millis((i * 137) % 1000));
        let id = a.reply(&format!("note plain{i}"))["id"].as_str().unwrap().to_owned();
        ms.push(ms_until(&mut owner, 30, "the owner gets the guest's note", |s| has_item(s, &id)));
    }
    println!("guest to owner, no keeper: {}", percentiles(ms));
    owner.quit();
    a.quit();
}

/// Spec 14.4 (K12, K13): a keeper that counts per account takes record 1 only with a sign-in it can check.
#[test]
fn keeping_needs_a_sign_in_when_the_keeper_asks() {
    fn accounts(certs: &Path) -> Vec<String> {
        // `miref-host.local` is the client id of the host's local sign-in (`identity::CLIENT_ID`).
        ["--accounts", "required", "--client-id", "miref-host.local", "--certs", certs.to_str().unwrap()]
            .map(str::to_owned).to_vec()
    }
    let mut w = World::new("accounts");
    let certs = w.dir.join("owner-certs.json");
    let mut owner = w.host("owner", "owner", &["--role", "edit", "--certs-out", certs.to_str().unwrap()]);
    owner.ready();
    owner.wait(30, "first guest link", |v| (v["type"] == "link").then_some(()));
    let args = accounts(&certs);
    w.keeper.restart_with(&args.iter().map(String::as_str).collect::<Vec<_>>());
    owner.reply("keep on");
    owner.wait_kept("keep on with the owner's account");
    owner.quit();

    // Another host on the same keeper, which trusts only the first owner's keys: no board, "sign-in needed".
    let boards = |w: &World| w.keeper.ls().lines().filter(|l| l.contains("rev=")).count();
    assert_eq!(boards(&w), 1, "{}", w.keeper.ls());
    let mut other = w.host("other", "other", &["--role", "edit"]);
    other.ready();
    other.wait(30, "first guest link", |v| (v["type"] == "link").then_some(()));
    other.reply("keep on");
    other.keep_until(60, "sign-in needed", |k| k["status"] == "sign-in-needed");
    assert_eq!(boards(&w), 1, "the keeper stored no new board: {}", w.keeper.ls());
    other.quit();
}
