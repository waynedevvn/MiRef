//! Two `miref-host` processes on a local `iroh-relay --dev`: the second joins with the first one's
//! view-only guest link as a native guest.
//!
//! Needs the `iroh-relay` binary (1.5.x, `--features server`). It is looked up in `$IROH_RELAY`, `PATH`,
//! `$CARGO_TARGET_DIR/tools/bin` (or `target/tools/bin`) and `/tmp/miref-web-arch/relay/bin`.
//! `bash crates/miref-host/tests/run.sh` installs it into `<target>/tools` when missing and runs this test.
use base64::Engine as _;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// A 1×1 PNG, so the board has one image blob to carry.
const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn relay_binary() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = std::env::var_os("IROH_RELAY") {
        candidates.push(PathBuf::from(p));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join("iroh-relay")));
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    candidates.push(target.join("tools/bin/iroh-relay"));
    candidates.push(PathBuf::from("/tmp/miref-web-arch/relay/bin/iroh-relay"));
    candidates.into_iter().find(|p| p.is_file())
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<Value>,
    name: &'static str,
    events: Vec<Value>,
}

impl Proc {
    fn spawn(name: &'static str, args: &[&str]) -> Self {
        Self::spawn_with(name, Path::new(env!("CARGO_BIN_EXE_miref-host")), args, &[])
    }

    fn spawn_with(name: &'static str, bin: &Path, args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut child = Command::new(bin)
            .args(args)
            .env_remove("MIREF_MESH")
            .env_remove("MIREF_MESH_NATIVE")
            .envs(envs.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| panic!("start {} ({}): {e}", name, bin.display()));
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
        Self { child, stdin, lines, name, events: Vec::new() }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").expect("write to host");
        self.stdin.flush().unwrap();
    }

    fn record_line(&mut self, v: &Value) {
        if v["type"] == "fatal" {
            panic!("[{}] fatal: {v}", self.name);
        }
        if v["type"] != "state" {
            self.events.push(v.clone());
        }
    }

    /// Pull any already-buffered JSON lines into `self.events`.
    fn drain(&mut self) {
        loop {
            match self.lines.try_recv() {
                Ok(v) => self.record_line(&v),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => panic!("[{}] exited unexpectedly", self.name),
            }
        }
    }

    fn event_mark(&mut self) -> usize {
        self.drain();
        self.events.len()
    }

    fn events_since(&mut self, mark: usize) -> &[Value] {
        self.drain();
        &self.events[mark..]
    }

    /// Next line matching `f` within `secs`; panics with the last lines seen otherwise.
    fn wait<T>(&mut self, secs: u64, what: &str, f: impl FnMut(&Value) -> Option<T>) -> T {
        self.wait_until(Instant::now() + Duration::from_secs(secs), what, f)
    }

    fn wait_until<T>(&mut self, end: Instant, what: &str, mut f: impl FnMut(&Value) -> Option<T>) -> T {
        let mut seen = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(v) => {
                    self.record_line(&v);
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

    /// Return a matching event recorded since `mark`, or wait for one until `end`.
    fn wait_event_until<T>(&mut self, mark: usize, end: Instant, what: &str, mut f: impl FnMut(&Value) -> Option<T>) -> T {
        self.drain();
        for v in &self.events[mark..] {
            if let Some(t) = f(v) {
                return t;
            }
        }
        self.wait_until(end, what, f)
    }

    fn wait_event<T>(&mut self, mark: usize, secs: u64, what: &str, f: impl FnMut(&Value) -> Option<T>) -> T {
        self.wait_event_until(mark, Instant::now() + Duration::from_secs(secs), what, f)
    }

    fn reply(&mut self, cmd: &str) -> Value {
        self.send(cmd);
        let name = cmd.split_whitespace().next().unwrap().to_owned();
        let reply = self.wait(20, &format!("reply to {cmd}"), |v| (v["type"] == "reply" && v["cmd"] == name).then(|| v.clone()));
        assert_eq!(reply["ok"], true, "[{}] {cmd} failed: {reply}", self.name);
        reply
    }

    fn state(&mut self) -> Value {
        self.send("state");
        self.wait(20, "state", |v| (v["type"] == "state").then(|| v.clone()))
    }

    /// Poll `state` until `f` holds.
    fn state_until(&mut self, secs: u64, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        self.state_until_deadline(Instant::now() + Duration::from_secs(secs), what, f)
    }

    fn state_until_deadline(&mut self, end: Instant, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        loop {
            let state = self.state();
            if f(&state) {
                return state;
            }
            if Instant::now() > end {
                panic!("[{}] {what} not reached before deadline; state: {state}", self.name);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    fn quit(mut self) {
        let _ = writeln!(self.stdin, "quit");
        let _ = self.stdin.flush();
        let end = Instant::now() + Duration::from_secs(10);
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

struct Relay(Child);

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_relay(dir: &Path) -> (Relay, String) {
    let bin = relay_binary().unwrap_or_else(|| {
        panic!(
            "iroh-relay not found. Run `bash crates/miref-host/tests/run.sh`, or install it with \
             `cargo install iroh-relay --version 1.5.0 --features server --locked --root <target>/tools`, \
             or point IROH_RELAY at the binary."
        )
    });
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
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
    let relay = Relay(child);
    let end = Instant::now() + Duration::from_secs(15);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < end, "iroh-relay did not listen on {port}");
        std::thread::sleep(Duration::from_millis(100));
    }
    (relay, format!("http://127.0.0.1:{port}"))
}

fn item<'a>(state: &'a Value, id: &str) -> &'a Value {
    state["items"].as_array().unwrap().iter().find(|i| i["id"] == id).unwrap_or_else(|| panic!("no item {id} in {state}"))
}

fn pos(state: &Value, id: &str) -> (f64, f64) {
    let i = item(state, id);
    (i["x"].as_f64().unwrap(), i["y"].as_f64().unwrap())
}

#[test]
fn view_only_guest_gets_the_board_and_live_moves_but_cannot_change_it() {
    let dir = std::env::temp_dir().join(format!("miref-host-test-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("images")).unwrap();
    let png = base64::engine::general_purpose::STANDARD.decode(PNG_1X1).unwrap();
    std::fs::write(dir.join("images/dot.png"), png).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let a_data = dir.join("a");
    let images = dir.join("images");
    let mut a = Proc::spawn("host", &[
        "--data", a_data.to_str().unwrap(), "--relay", &relay_url, "--role", "view",
        "--name", "Host A", "--images", images.to_str().unwrap(),
    ]);
    let a_ready = a.wait(60, "host ready", |v| (v["type"] == "ready").then(|| v.clone()));
    let link = a.wait(30, "guest link", |v| (v["type"] == "link").then(|| v["url"].as_str().unwrap().to_owned()));
    let board = a_ready["board"].as_str().unwrap().to_owned();
    assert!(link.contains(&board) && link.contains("&l=") && link.contains("&s="), "{link}");
    let a_state = a.state();
    let a_items = a_state["items"].as_array().unwrap().len();
    assert!(a_items > 5, "fixture board has items: {a_state}");
    // dot.png plus one synthetic image for each of the nine fixture plates.
    let blob_total = 1 + ref_core::fixtures::ART.len() as u64;
    assert_eq!(a_state["blobs"]["total"], blob_total, "the images are on the board: {a_state}");
    assert_eq!(a_state["blobs"]["have"], blob_total);
    let images: Vec<&Value> = a_state["items"].as_array().unwrap().iter().filter(|i| i["kind"] == "image").collect();
    assert!(images.len() >= ref_core::fixtures::ART.len(), "{a_state}");
    assert!(images.iter().all(|i| i["asset"].is_string()), "every fixture plate has media: {a_state}");

    let b_data = dir.join("b");
    let mut b = Proc::spawn("guest", &["--data", b_data.to_str().unwrap(), "--relay", &relay_url, "--join", &link, "--name", "Guest B"]);
    let b_node = b.wait(60, "guest ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));

    // Guest admitted: the host's signed list holds the guest device, view only.
    let a_state = a.state_until(45, "guest admitted", |s| {
        s["guests"].as_array().unwrap().iter().any(|g| g["node"] == b_node.as_str())
    });
    let guest = a_state["guests"].as_array().unwrap().iter().find(|g| g["node"] == b_node.as_str()).unwrap();
    assert_eq!(guest["role"], "viewer", "{guest}");
    assert_eq!(guest["name"], "Guest B", "{guest}");

    // Document arrives: same items, read-only, no longer waiting; the image blob follows.
    let b_state = b.state_until(45, "document on the guest", |s| {
        s["hasBoard"] == true && s["items"].as_array().unwrap().len() == a_items && s["waiting"] == false
    });
    assert_eq!(b_state["board"], board.as_str());
    assert_eq!(b_state["readOnly"], true, "view-only guest must be read-only: {b_state}");
    b.state_until(45, "image blobs on the guest", |s| s["blobs"]["have"] == blob_total && s["blobs"]["total"] == blob_total);

    // A host `move` reaches the guest.
    let target = "page-1";
    let before = pos(&a.state(), target);
    let moved = a.reply(&format!("move {target} 40 -25"));
    let after = (moved["x"].as_f64().unwrap(), moved["y"].as_f64().unwrap());
    assert_eq!(after, (before.0 + 40., before.1 - 25.));
    b.state_until(20, "host move on the guest", |s| pos(s, target) == after);

    // The guest cannot edit through the core.
    b.send(&format!("move {target} 5 5"));
    let refused = b.wait(20, "refused move", |v| (v["type"] == "reply" && v["cmd"] == "move").then(|| v.clone()));
    assert_eq!(refused["ok"], false, "{refused}");

    // A `Doc` from the view-only guest reaches the host and is dropped there.
    let forged = b.reply(&format!("forge-move {target} 999 999"));
    assert!(forged["bytes"].as_u64().unwrap() > 0);
    a.wait(20, "forged doc at the host transport", |v| (v["type"] == "docUpdate" && v["node"] == b_node.as_str()).then_some(()));
    std::thread::sleep(Duration::from_millis(1500));
    let a_state = a.state();
    assert_eq!(pos(&a_state, target), after, "host must drop a Doc from a view-only guest");
    // And the host's next edit still reaches the guest, which never applied its own forgery.
    let moved = a.reply(&format!("move {target} -10 0"));
    let after = (moved["x"].as_f64().unwrap(), moved["y"].as_f64().unwrap());
    b.state_until(20, "second host move on the guest", |s| pos(s, target) == after);

    // `note` reaches the guest too.
    let note = a.reply("note hello from the host");
    let note_id = note["id"].as_str().unwrap().to_owned();
    b.state_until(20, "note on the guest", |s| s["items"].as_array().unwrap().iter().any(|i| i["id"] == note_id.as_str()));

    b.quit();
    a.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn approval_link_waits_for_approve_and_remove_guest_and_revoke_take_effect() {
    let dir = std::env::temp_dir().join(format!("miref-host-approval-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);
    let a_data = dir.join("a");
    let mut a = Proc::spawn("host", &["--data", a_data.to_str().unwrap(), "--relay", &relay_url, "--approval", "--name", "Host A"]);
    let link = a.wait(60, "guest link", |v| (v["type"] == "link").then(|| v["url"].as_str().unwrap().to_owned()));

    let b_data = dir.join("b");
    let mut b = Proc::spawn("guest", &["--data", b_data.to_str().unwrap(), "--relay", &relay_url, "--join", &link, "--name", "Guest B"]);
    let b_node = b.wait(60, "guest ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));
    a.wait(30, "guest seen by the host", |v| (v["type"] == "peerSeen" && v["node"] == b_node.as_str()).then_some(()));

    // Waiting: the guest has no board and is not on the list until `approve`.
    std::thread::sleep(Duration::from_millis(1500));
    let b_state = b.state();
    assert_eq!(b_state["waiting"], true, "{b_state}");
    assert_eq!(b_state["hasBoard"], false, "{b_state}");
    assert!(a.state()["guests"].as_array().unwrap().is_empty());
    a.reply(&format!("approve {b_node}"));
    let a_state = a.state_until(20, "approved guest listed", |s| s["guests"].as_array().unwrap().iter().any(|g| g["node"] == b_node.as_str()));
    assert_eq!(a_state["links"][0]["uses"], 1, "{a_state}");
    b.state_until(45, "approved guest gets the board", |s| s["hasBoard"] == true && s["waiting"] == false);

    // `revoke` marks the link revoked in the signed list.
    let revoked = a.reply(&format!("revoke {link}"));
    let link_id = revoked["link"].as_str().unwrap().to_owned();
    let a_state = a.state();
    let entry = a_state["links"].as_array().unwrap().iter().find(|l| l["id"] == link_id.as_str()).unwrap();
    assert_eq!(entry["revoked"], true, "{a_state}");

    // `remove-guest` drops the guest from the host's list, and the guest learns it lost access.
    a.reply(&format!("remove-guest {b_node}"));
    assert!(a.state()["guests"].as_array().unwrap().iter().all(|g| g["node"] != b_node.as_str()));
    b.state_until(20, "guest list without the guest", |s| s["guests"].as_array().unwrap().iter().all(|g| g["node"] != b_node.as_str()));

    b.quit();
    a.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn editor_guest_edits_reach_the_owner_until_it_is_set_to_view() {
    let dir = std::env::temp_dir().join(format!("miref-host-edit-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png_path = dir.join("guest-dot.png");
    std::fs::write(&png_path, base64::engine::general_purpose::STANDARD.decode(PNG_1X1).unwrap()).unwrap();
    let (_relay, relay_url) = start_relay(&dir);
    let a_data = dir.join("a");
    let mut a = Proc::spawn("host", &["--data", a_data.to_str().unwrap(), "--relay", &relay_url, "--role", "edit", "--name", "Host A"]);
    let link = a.wait(60, "guest link", |v| (v["type"] == "link").then(|| v["url"].as_str().unwrap().to_owned()));
    let b_data = dir.join("b");
    let mut b = Proc::spawn("guest", &["--data", b_data.to_str().unwrap(), "--relay", &relay_url, "--join", &link, "--name", "Guest B"]);
    let b_node = b.wait(60, "guest ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));
    let b_state = b.state_until(45, "editor guest has the board", |s| s["hasBoard"] == true && s["waiting"] == false);
    assert_eq!(b_state["readOnly"], false, "an editor link must not be read-only: {b_state}");

    // The guest's note reaches the owner.
    let note_id = b.reply("note typed on the guest")["id"].as_str().unwrap().to_owned();
    a.state_until(30, "guest note on the owner", |s| s["items"].as_array().unwrap().iter().any(|i| i["id"] == note_id.as_str()));

    // Text edit and delete go through the core too.
    b.reply(&format!("text {note_id} edited text"));
    a.state_until(30, "text edit on the owner", |s| item(s, &note_id)["text"] == "edited text");

    // The guest's image: its blob reaches the owner.
    let added = b.reply(&format!("add-image {}", png_path.display()));
    let asset = added["asset"].as_str().unwrap().to_owned();
    let image_id = added["id"].as_str().unwrap().to_owned();
    let held = b.reply(&format!("blob {asset}"));
    assert_eq!(held["have"], true, "{held}");
    let a_state = a.state_until(45, "guest image blob on the owner", |s| {
        s["items"].as_array().unwrap().iter().any(|i| i["id"] == image_id.as_str())
    });
    assert!(a_state["items"].as_array().unwrap().iter().any(|i| i["id"] == image_id.as_str()));
    let end = Instant::now() + Duration::from_secs(45);
    let on_owner = loop {
        let r = a.reply(&format!("blob {asset}"));
        if r["have"] == true || Instant::now() > end {
            break r;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    assert_eq!(on_owner["have"], true, "the owner never got the blob: {on_owner}");
    assert_eq!(on_owner["blake3"], held["blake3"]);

    // Back to view: the guest's next edit leaves the owner's document alone.
    let hash_before = a.reply("doc-hash")["hash"].as_str().unwrap().to_owned();
    b.state_until(20, "guest in sync", |s| s["docHash"] == hash_before.as_str());
    a.reply(&format!("set-guest-role {b_node} view"));
    b.state_until(30, "guest now read-only with refetched board", |s| {
        s["readOnly"] == true && s["hasBoard"] == true
    });
    b.send("note after the role change");
    let refused = b.wait(20, "refused note", |v| (v["type"] == "reply" && v["cmd"] == "note").then(|| v.clone()));
    assert_eq!(refused["ok"], false, "{refused}");
    b.reply("forge-move page-1 77 77");
    a.wait(20, "forged doc at the owner transport", |v| (v["type"] == "docUpdate" && v["node"] == b_node.as_str()).then_some(()));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(a.reply("doc-hash")["hash"], hash_before.as_str(), "owner must drop the edit of a view-only guest");

    b.quit();
    a.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reopened_guest_reconnects_without_link_and_removed_guest_does_not() {
    let dir = std::env::temp_dir().join(format!("miref-host-reopen-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let owner_data = dir.join("owner");
    let mut owner = Proc::spawn("owner", &[
        "--data", owner_data.to_str().unwrap(), "--relay", &relay_url, "--role", "edit", "--name", "Owner",
    ]);
    let link = owner.wait(60, "guest link", |v| (v["type"] == "link").then(|| v["url"].as_str().unwrap().to_owned()));

    let guest_data = dir.join("guest");
    let mut g1 = Proc::spawn("guest-join", &[
        "--data", guest_data.to_str().unwrap(), "--relay", &relay_url, "--join", &link, "--name", "Guest B",
    ]);
    let guest_node = g1.wait(60, "guest ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));
    g1.state_until(45, "guest has board", |s| {
        s["hasBoard"] == true && s["waiting"] == false && s["readOnly"] == false
    });
    owner.wait(30, "owner sees guest peerUp", |v| {
        (v["type"] == "peerUp" && v["node"] == guest_node.as_str()).then_some(())
    });

    // Guest quits; owner sees peerDown and adds a note while guest is offline.
    g1.quit();
    owner.wait(30, "owner sees guest peerDown", |v| {
        (v["type"] == "peerDown" && v["node"] == guest_node.as_str()).then_some(())
    });
    let offline_note = owner.reply("note added while guest offline")["id"].as_str().unwrap().to_owned();

    // Guest restarts on the same --data WITHOUT --join: must reconnect to owner and catch up.
    let mut g2 = Proc::spawn("guest-reopen", &[
        "--data", guest_data.to_str().unwrap(), "--relay", &relay_url, "--name", "Guest B",
    ]);
    let g2_node = g2.wait(60, "reopened guest ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));
    assert_eq!(g2_node, guest_node);
    owner.wait(30, "owner sees reopened guest peerUp", |v| {
        (v["type"] == "peerUp" && v["node"] == guest_node.as_str()).then_some(())
    });
    g2.state_until(30, "reopened guest gets offline note", |s| {
        s["items"].as_array().unwrap().iter().any(|i| i["id"] == offline_note.as_str())
    });
    let back_note = g2.reply("note back from reopened guest")["id"].as_str().unwrap().to_owned();
    owner.state_until(30, "owner gets note from reopened guest", |s| {
        s["items"].as_array().unwrap().iter().any(|i| i["id"] == back_note.as_str())
    });
    let owner_hash = owner.reply("doc-hash")["hash"].as_str().unwrap().to_owned();
    g2.state_until(20, "reopened guest matches owner doc-hash", |s| s["docHash"] == owner_hash.as_str());

    // Guest quits again; owner removes the guest while offline and adds another note.
    g2.quit();
    owner.wait(30, "owner sees second peerDown", |v| {
        (v["type"] == "peerDown" && v["node"] == guest_node.as_str()).then_some(())
    });
    owner.reply(&format!("remove-guest {guest_node}"));
    let _ = owner.reply("note after removal");

    // Reopen once: removed-while-offline guest receives the removal record and closes the board without peerUp.
    let mut g3 = Proc::spawn("guest-removed", &[
        "--data", guest_data.to_str().unwrap(), "--relay", &relay_url, "--name", "Guest B",
    ]);
    g3.wait(60, "removed guest ready", |v| (v["type"] == "ready").then_some(()));
    g3.state_until(30, "removed guest closes board", |s| s["hasBoard"] == false);
    assert!(owner.state()["peers"].as_array().unwrap().is_empty(), "removed guest must not reach peerUp");
    g3.quit();

    // Reopen again after learning of removal: sync does not start at all.
    let mut g4 = Proc::spawn("guest-after-removal", &[
        "--data", guest_data.to_str().unwrap(), "--relay", &relay_url, "--name", "Guest B",
    ]);
    g4.wait(30, "removed guest coreError", |v| (v["type"] == "coreError").then_some(()));
    assert_eq!(g4.state()["syncRunning"], false);
    assert!(owner.state()["peers"].as_array().unwrap().is_empty());

    g4.quit();
    owner.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

fn has_peer(state: &Value, node: &str) -> bool {
    state["peers"].as_array().unwrap().iter().any(|p| p["node"] == node)
}

fn has_item(state: &Value, id: &str) -> bool {
    state["items"].as_array().unwrap().iter().any(|i| i["id"] == id)
}

fn guest_role<'a>(state: &'a Value, node: &str) -> Option<&'a str> {
    state["guests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["node"] == node)
        .and_then(|g| g["role"].as_str())
}

fn current_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_miref-host"))
}

const MESH_NATIVE: &[(&str, &str)] = &[("MIREF_MESH_NATIVE", "1")];
const NATIVE_OFF: &[(&str, &str)] = &[("MIREF_MESH_NATIVE", "0")];

fn start_edit_trio(
    dir: &Path,
    relay_url: &str,
    owner_bin: &Path,
    owner_envs: &[(&str, &str)],
    a_bin: &Path,
    a_envs: &[(&str, &str)],
    b_bin: &Path,
    b_envs: &[(&str, &str)],
) -> (Proc, Proc, String, Proc, String) {
    let owner_data = dir.join("owner");
    let mut owner = Proc::spawn_with(
        "owner",
        owner_bin,
        &["--data", owner_data.to_str().unwrap(), "--relay", relay_url, "--role", "edit", "--name", "Owner"],
        owner_envs,
    );
    let link = owner.wait(60, "guest link", |v| (v["type"] == "link").then(|| v["url"].as_str().unwrap().to_owned()));

    let a_data = dir.join("guest-a");
    let mut a = Proc::spawn_with(
        "guest-a",
        a_bin,
        &["--data", a_data.to_str().unwrap(), "--relay", relay_url, "--join", &link, "--name", "Guest A"],
        a_envs,
    );
    let b_data = dir.join("guest-b");
    let mut b = Proc::spawn_with(
        "guest-b",
        b_bin,
        &["--data", b_data.to_str().unwrap(), "--relay", relay_url, "--join", &link, "--name", "Guest B"],
        b_envs,
    );

    let a_node = a.wait(60, "guest A ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));
    let b_node = b.wait(60, "guest B ready", |v| (v["type"] == "ready").then(|| v["node"].as_str().unwrap().to_owned()));
    a.state_until(45, "guest A has board", |s| s["hasBoard"] == true && s["waiting"] == false && s["readOnly"] == false);
    b.state_until(45, "guest B has board", |s| s["hasBoard"] == true && s["waiting"] == false && s["readOnly"] == false);
    (owner, a, a_node, b, b_node)
}

fn wait_meshed(a: &mut Proc, a_node: &str, b: &mut Proc, b_node: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    a.state_until_deadline(deadline, "A lists B in peers", |s| has_peer(s, b_node));
    b.state_until_deadline(deadline, "B lists A in peers", |s| has_peer(s, a_node));
}

#[test]
fn guests_connect_to_each_other_and_keep_syncing_when_the_owner_stops() {
    let dir = std::env::temp_dir().join(format!("miref-host-mesh-sync-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let bin = current_bin();
    // Default settings: native guests connect to each other (owner decision 23/11).
    let (owner, mut a, a_node, mut b, b_node) = start_edit_trio(&dir, &relay_url, bin, &[], bin, &[], bin, &[]);
    wait_meshed(&mut a, &a_node, &mut b, &b_node);

    // Stop the owner completely; guests must continue syncing directly.
    owner.quit();

    let note_id = a.reply("note without owner")["id"].as_str().unwrap().to_owned();
    let b_state = b.state_until(15, "B gets A's note without owner", |s| has_item(s, &note_id));
    let before = pos(&b_state, &note_id);

    let moved = b.reply(&format!("move {note_id} 35 -20"));
    let after = (moved["x"].as_f64().unwrap(), moved["y"].as_f64().unwrap());
    assert_eq!(after, (before.0 + 35., before.1 - 20.));
    a.state_until(15, "A sees B's move without owner", |s| pos(s, &note_id) == after);

    b.quit();
    a.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_removed_guest_loses_the_other_guest_too() {
    let dir = std::env::temp_dir().join(format!("miref-host-mesh-revoke-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let bin = current_bin();
    let (mut owner, mut a, a_node, mut b, b_node) =
        start_edit_trio(&dir, &relay_url, bin, &[], bin, MESH_NATIVE, bin, MESH_NATIVE);
    wait_meshed(&mut a, &a_node, &mut b, &b_node);

    let b_mark = b.event_mark();
    owner.reply(&format!("remove-guest {b_node}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    a.state_until_deadline(deadline, "A drops removed guest B", |s| !has_peer(s, &b_node));
    b.state_until_deadline(deadline, "B closes board after removal", |s| s["hasBoard"] == false);
    b.wait_event_until(b_mark, deadline, "B prints peerDown for A", |v| {
        (v["type"] == "peerDown" && v["node"] == a_node.as_str()).then_some(())
    });

    let note_id = a.reply("note after B removed")["id"].as_str().unwrap().to_owned();
    owner.state_until(15, "owner gets A's note", |s| has_item(s, &note_id));
    assert!(!has_peer(&a.state(), &b_node), "A must still not list removed guest B");

    b.quit();
    a.quit();
    owner.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_guests_do_not_connect_to_each_other_with_the_switch_off() {
    let dir = std::env::temp_dir().join(format!("miref-host-mesh-default-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let bin = current_bin();
    let (owner, mut a, a_node, mut b, b_node) =
        start_edit_trio(&dir, &relay_url, bin, &[], bin, NATIVE_OFF, bin, NATIVE_OFF);

    // Settle (2 s) + grace (3 s) + margin: neither guest may mesh with the switch off.
    std::thread::sleep(Duration::from_secs(8));
    assert!(!has_peer(&a.state(), &b_node), "A must not list B with MIREF_MESH_NATIVE=0");
    assert!(!has_peer(&b.state(), &a_node), "B must not list A with MIREF_MESH_NATIVE=0");

    let note_id = a.reply("note via owner by default")["id"].as_str().unwrap().to_owned();
    b.state_until(15, "B gets A's note through owner", |s| has_item(s, &note_id));
    assert!(!has_peer(&a.state(), &b_node));
    assert!(!has_peer(&b.state(), &a_node));

    b.quit();
    a.quit();
    owner.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_owner_without_mesh_behaves_as_before() {
    let dir = std::env::temp_dir().join(format!("miref-host-mesh-off-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let bin = current_bin();
    let (owner, mut a, a_node, mut b, b_node) =
        start_edit_trio(&dir, &relay_url, bin, &[("MIREF_MESH", "0")], bin, MESH_NATIVE, bin, MESH_NATIVE);

    // Settle (2 s) + grace (3 s) + margin: owner advertises nothing with MIREF_MESH=0.
    std::thread::sleep(Duration::from_secs(8));
    assert!(!has_peer(&a.state(), &b_node), "A must not list B when owner has MIREF_MESH=0");
    assert!(!has_peer(&b.state(), &a_node), "B must not list A when owner has MIREF_MESH=0");

    let note_id = a.reply("note via non-mesh owner")["id"].as_str().unwrap().to_owned();
    b.state_until(15, "B gets A's note through non-mesh owner", |s| has_item(s, &note_id));
    assert!(!has_peer(&a.state(), &b_node));
    assert!(!has_peer(&b.state(), &a_node));

    b.quit();
    a.quit();
    owner.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_guest_set_to_view_is_ignored_by_the_other_guest() {
    let dir = std::env::temp_dir().join(format!("miref-host-mesh-viewer-{}-{}", std::process::id(), identity_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (_relay, relay_url) = start_relay(&dir);

    let bin = current_bin();
    let (mut owner, mut a, a_node, mut b, b_node) =
        start_edit_trio(&dir, &relay_url, bin, &[], bin, MESH_NATIVE, bin, MESH_NATIVE);
    wait_meshed(&mut a, &a_node, &mut b, &b_node);

    let hash_before = a.reply("doc-hash")["hash"].as_str().unwrap().to_owned();
    let page1_before = pos(&a.state(), "page-1");
    b.state_until(20, "B synced before role change", |s| s["docHash"] == hash_before.as_str());

    let a_mark = a.event_mark();
    owner.reply(&format!("set-guest-role {b_node} view"));
    a.state_until(20, "A sees B as viewer", |s| guest_role(s, &b_node) == Some("viewer"));
    b.state_until(20, "B becomes read-only", |s| s["readOnly"] == true && s["hasBoard"] == true);

    let events_for_b: Vec<Value> =
        a.events_since(a_mark).iter().filter(|v| v["node"] == b_node.as_str()).cloned().collect();
    assert!(events_for_b.is_empty(), "A should print nothing new for B on role change: {events_for_b:?}");
    assert!(has_peer(&a.state(), &b_node), "B stays connected to A after becoming a viewer");

    let forge_mark = a.event_mark();
    let forged = b.reply("forge-move page-1 77 77");
    assert!(forged["bytes"].as_u64().unwrap() > 0);
    a.wait_event(forge_mark, 20, "forged docUpdate from B at A's transport", |v| {
        (v["type"] == "docUpdate" && v["node"] == b_node.as_str()).then_some(())
    });
    assert_eq!(
        a.reply("doc-hash")["hash"],
        hash_before.as_str(),
        "A must drop forged edits from a viewer guest"
    );

    let note_id = a.reply("note after B became viewer")["id"].as_str().unwrap().to_owned();
    b.state_until(15, "viewer B still gets A's note", |s| has_item(s, &note_id));
    assert_eq!(pos(&a.state(), "page-1"), page1_before, "forged move must never take effect on A");

    b.quit();
    a.quit();
    owner.quit();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs MIREF_OLD_HOST"]
fn an_old_build_keeps_syncing_with_new_ones() {
    let old_bin = PathBuf::from(
        std::env::var("MIREF_OLD_HOST").expect("set MIREF_OLD_HOST to a miref-host built from 9bf4303"),
    );
    assert!(old_bin.is_file(), "MIREF_OLD_HOST is not a file: {}", old_bin.display());
    let new_bin = current_bin();

    fn assert_no_peer_down(p: &mut Proc, mark: usize, phase: &str) {
        let downs: Vec<Value> = p.events_since(mark).iter().filter(|v| v["type"] == "peerDown").cloned().collect();
        assert!(downs.is_empty(), "[{}] printed peerDown during {phase}: {downs:?}", p.name);
    }

    // (a) Old owner + two new guests: notes pass both ways, and for 60 s no process prints peerDown.
    {
        let dir = std::env::temp_dir().join(format!("miref-host-old-a-{}-{}", std::process::id(), identity_suffix()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (_relay, relay_url) = start_relay(&dir);

        let (mut owner, mut a, a_node, mut b, b_node) =
            start_edit_trio(&dir, &relay_url, &old_bin, &[], new_bin, MESH_NATIVE, new_bin, MESH_NATIVE);
        owner.state_until(20, "old owner sees both guests", |s| has_peer(s, &a_node) && has_peer(s, &b_node));

        let (o_mark, a_mark, b_mark) = (owner.event_mark(), a.event_mark(), b.event_mark());
        let start = Instant::now();

        let n1 = owner.reply("note from old owner")["id"].as_str().unwrap().to_owned();
        a.state_until(15, "guest A gets old owner note", |s| has_item(s, &n1));
        b.state_until(15, "guest B gets old owner note", |s| has_item(s, &n1));

        let n2 = a.reply("note from new guest A")["id"].as_str().unwrap().to_owned();
        owner.state_until(15, "old owner gets A note", |s| has_item(s, &n2));
        b.state_until(15, "guest B gets A note", |s| has_item(s, &n2));

        let n3 = b.reply("note from new guest B")["id"].as_str().unwrap().to_owned();
        owner.state_until(15, "old owner gets B note", |s| has_item(s, &n3));
        a.state_until(15, "guest A gets B note", |s| has_item(s, &n3));

        while start.elapsed() < Duration::from_secs(60) {
            assert_no_peer_down(&mut owner, o_mark, "case (a)");
            assert_no_peer_down(&mut a, a_mark, "case (a)");
            assert_no_peer_down(&mut b, b_mark, "case (a)");
            std::thread::sleep(Duration::from_millis(500));
        }

        let n4 = owner.reply("note late from old owner")["id"].as_str().unwrap().to_owned();
        a.state_until(15, "guest A gets late owner note", |s| has_item(s, &n4));
        b.state_until(15, "guest B gets late owner note", |s| has_item(s, &n4));
        let n5 = a.reply("note late from new guest A")["id"].as_str().unwrap().to_owned();
        owner.state_until(15, "old owner gets late A note", |s| has_item(s, &n5));
        assert_no_peer_down(&mut owner, o_mark, "case (a) end");
        assert_no_peer_down(&mut a, a_mark, "case (a) end");
        assert_no_peer_down(&mut b, b_mark, "case (a) end");

        b.quit();
        a.quit();
        owner.quit();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // (b) New owner + one old guest + one new guest (switch on): notes pass both ways, no peerDown
    // for 60 s, and the new guest never lists the old guest.
    {
        let dir = std::env::temp_dir().join(format!("miref-host-old-b-{}-{}", std::process::id(), identity_suffix()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (_relay, relay_url) = start_relay(&dir);

        let (mut owner, mut old_g, old_node, mut new_g, new_node) =
            start_edit_trio(&dir, &relay_url, new_bin, &[], &old_bin, &[], new_bin, MESH_NATIVE);
        owner.state_until(20, "new owner sees both guests", |s| has_peer(s, &old_node) && has_peer(s, &new_node));

        let (o_mark, old_mark, new_mark) = (owner.event_mark(), old_g.event_mark(), new_g.event_mark());
        let start = Instant::now();

        let n1 = old_g.reply("note from old guest")["id"].as_str().unwrap().to_owned();
        owner.state_until(15, "new owner gets old guest note", |s| has_item(s, &n1));
        new_g.state_until(15, "new guest gets old guest note", |s| has_item(s, &n1));

        let n2 = new_g.reply("note from new guest")["id"].as_str().unwrap().to_owned();
        owner.state_until(15, "new owner gets new guest note", |s| has_item(s, &n2));
        old_g.state_until(15, "old guest gets new guest note", |s| has_item(s, &n2));

        let mut last_peer_check = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            assert_no_peer_down(&mut owner, o_mark, "case (b)");
            assert_no_peer_down(&mut old_g, old_mark, "case (b)");
            assert_no_peer_down(&mut new_g, new_mark, "case (b)");
            if last_peer_check.elapsed() >= Duration::from_secs(5) {
                last_peer_check = Instant::now();
                assert!(!has_peer(&new_g.state(), &old_node), "new guest must never list old guest");
            }
            std::thread::sleep(Duration::from_millis(500));
        }

        let n3 = old_g.reply("note late from old guest")["id"].as_str().unwrap().to_owned();
        new_g.state_until(15, "new guest gets late old guest note", |s| has_item(s, &n3));
        let n4 = new_g.reply("note late from new guest")["id"].as_str().unwrap().to_owned();
        old_g.state_until(15, "old guest gets late new guest note", |s| has_item(s, &n4));

        assert_no_peer_down(&mut owner, o_mark, "case (b) end");
        assert_no_peer_down(&mut old_g, old_mark, "case (b) end");
        assert_no_peer_down(&mut new_g, new_mark, "case (b) end");
        assert!(!has_peer(&new_g.state(), &old_node), "new guest must never list old guest");
        let saw_old_up = new_g.events_since(0).iter().any(|v| v["type"] == "peerUp" && v["node"] == old_node.as_str());
        assert!(!saw_old_up, "new guest must never have had peerUp for old guest");

        new_g.quit();
        old_g.quit();
        owner.quit();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn identity_suffix() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() % 1_000_000
}
