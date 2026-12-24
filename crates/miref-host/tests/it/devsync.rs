//! devsync end to end (plan 2026-12-16-devsync, §5): several devices of one Google account against a real
//! `miref-keeper --accounts required --certs` and a local relay, as real `miref-host --home` processes that quit
//! for real between steps. A device is a data folder (`a`, `b`); all share one Google key and one sub through
//! `--account-dir`, and each keeps its own account key in `<data>/account-key.json`.
//!
//! Needs `iroh-relay` and `miref-keeper` like `keeper.rs` (`bash crates/miref-host/tests/run.sh`).
use crate::keeper::{Proc, World};
use miref_host::identity::{CLIENT_ID, LocalSignIn};
use serde_json::Value;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const EMAIL: &str = "owner@miref.local";

/// One Google signing key for all tests (a 2048-bit RSA key takes seconds in a debug build).
fn google_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("miref-devsync-key-{}", std::process::id()));
        LocalSignIn::shared(&dir, "key", EMAIL).expect("make the test Google key");
        let bytes = std::fs::read(dir.join("google-key.json")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        bytes
    })
}

/// A relay and a keeper that checks accounts against the shared test key.
fn world(tag: &str) -> World {
    let mut w = World::new(tag);
    let acct = w.dir.join("acct");
    std::fs::create_dir_all(&acct).unwrap();
    std::fs::write(acct.join("google-key.json"), google_key()).unwrap();
    LocalSignIn::shared(&acct, "key", EMAIL).unwrap();
    let certs = acct.join("certs.json");
    w.keeper.restart_with(&["--accounts", "required", "--client-id", CLIENT_ID, "--certs", certs.to_str().unwrap()]);
    w
}

/// Start device `name` (its own data folder) on Home.
fn dev(w: &World, name: &'static str, extra: &[&str]) -> Proc {
    let acct = w.dir.join("acct");
    let mut args = vec!["--home", "--account-dir", acct.to_str().unwrap(), "--email", EMAIL];
    args.extend_from_slice(extra);
    w.host(name, name, &args)
}

impl Proc {
    /// Poll `cmd` (a command that answers with state) until `f` holds.
    fn until(&mut self, secs: u64, what: &str, cmd: &str, f: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            let v = self.try_reply(cmd);
            if v["ok"] == true && f(&v) {
                return v;
            }
            assert!(Instant::now() < end, "[{}] {what} not reached in {secs} s; {cmd}: {v}", self.name);
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn key_ready(&mut self) {
        self.until(60, "account key ready", "akey", |k| k["state"] == "ready");
    }

    /// The `boards` row of a board by title.
    fn board_row(&mut self, title: &str) -> Option<Value> {
        let v = self.reply("boards");
        v["boards"].as_array().unwrap().iter().find(|b| b["title"] == title).cloned()
    }

    fn wait_online(&mut self, title: &str) {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let row = self.board_row(title);
            if row.as_ref().is_some_and(|r| r["state"] == "Online") {
                return;
            }
            assert!(Instant::now() < end, "[{}] {title} not online in 60 s: {row:?}", self.name);
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn remote_titles(&mut self) -> Vec<String> {
        let v = self.reply("remote");
        let mut t: Vec<String> = v["remote"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_owned()).collect();
        t.sort();
        t
    }

    fn wait_remote(&mut self, titles: &[&str]) {
        self.wait_remote_for(60, titles);
    }

    fn wait_remote_for(&mut self, secs: u64, titles: &[&str]) {
        let mut want: Vec<String> = titles.iter().map(|s| s.to_string()).collect();
        want.sort();
        self.until(secs, &format!("remote boards {want:?}"), "remote", |v| {
            let mut got: Vec<String> = v["remote"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_owned()).collect();
            got.sort();
            got == want
        });
    }

    /// Open a board of Home that is on this device (waits for it to be open).
    fn open_local(&mut self, title: &str) {
        self.reply(&format!("open-board {title}"));
        self.state_until(30, "board open", |s| s["hasBoard"] == true && s["title"] == title);
    }

    /// Open a board of "On another device" and wait until it is open here.
    fn open_remote(&mut self, title: &str) {
        self.until(60, "listed", "remote", |v| v["remote"].as_array().unwrap().iter().any(|r| r["title"] == title));
        self.reply(&format!("open-remote {title}"));
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let s = self.state();
            if s["hasBoard"] == true && s["title"] == title {
                return;
            }
            if Instant::now() > end {
                let (remote, boards) = (self.try_reply("remote"), self.try_reply("boards"));
                panic!("[{}] remote board {title} not open in 60 s\nstate: {s}\nremote: {remote}\nboards: {boards}", self.name);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn has_note(&mut self, text: &str, secs: u64) -> Value {
        self.state_until(secs, &format!("note {text:?}"), |s| s["items"].as_array().unwrap().iter().any(|i| i["text"] == text))
    }

    /// Add a note and wait until the keeper holds it.
    fn note_kept(&mut self, text: &str) {
        self.reply(&format!("note {text}"));
        self.wait_kept(&format!("note {text} on the keeper"));
    }
}

/// Wait until the keeper holds `n` cards (`card.bin` in a board folder): "Online" on a device says the copy is kept,
/// the card that lists it on the account's other devices follows a moment later.
fn wait_cards(w: &World, n: usize) {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let cards = std::fs::read_dir(w.keeper.data.join("boards"))
            .map(|d| d.filter_map(Result::ok).filter(|e| e.path().join("card.bin").is_file()).count())
            .unwrap_or(0);
        if cards >= n {
            return;
        }
        assert!(Instant::now() < end, "the keeper has {cards} of {n} cards after 30 s: {}", w.keeper.ls());
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// B asks to be added; the first request A shows carries B's device code; A adds. Both stay on.
fn add_device(w: &World, a: &mut Proc) -> Proc {
    let mut b = dev(w, "b", &[]);
    let asking = b.until(60, "B asking", "akey", |k| k["state"] == "asking");
    let code = asking["code"].as_str().unwrap().to_owned();
    assert!(!code.is_empty());
    let on_a = a.until(60, "A shows B's request", "akey", |k| !k["requests"].as_array().unwrap().is_empty());
    assert_eq!(on_a["requests"][0]["code"], code.as_str(), "both devices show the same device code");
    assert_eq!(b.reply("remote")["remote"].as_array().unwrap().len(), 0, "B lists nothing before it has the key");
    a.reply("approve-device");
    b.key_ready();
    b
}

/// The first device of the account: key, registered, recovery code (returned).
fn first_device(w: &World) -> (Proc, String) {
    let mut a = dev(w, "a", &[]);
    a.key_ready();
    let code = a.reply("recovery-code")["code"].as_str().expect("a recovery code").to_owned();
    assert_eq!(code.len(), 64, "{code}");
    (a, code)
}

/// Checks 9 and 1: first device, add a device, two boards (one with images, one closed), edits both ways.
#[test]
fn first_device_adds_a_second_and_boards_travel() {
    let w = world("ds-add");
    let (mut a, _code) = first_device(&w);
    assert_eq!(a.reply("akey")["codeSaved"], false);
    a.reply("mark-code-saved");
    // "Closed" is made first and closed, so the lead takes it from the folder; "Pics" stays open with its images.
    a.reply("new-board Closed plain");
    a.reply("close-board");
    a.reply("new-board Pics");
    let total = a.state()["blobs"]["total"].as_u64().unwrap();
    assert!(total > 0, "the fixture board has images");
    a.wait_online("Pics");
    a.wait_online("Closed");
    wait_cards(&w, 2);
    a.quit();

    // B asks while A is off: nothing to approve it yet. A comes back and approves.
    let mut b = dev(&w, "b", &[]);
    let asking = b.until(60, "B asking", "akey", |k| k["state"] == "asking");
    let code = asking["code"].as_str().unwrap().to_owned();
    assert_eq!(b.reply("remote")["remote"].as_array().unwrap().len(), 0);
    let mut a = dev(&w, "a", &[]);
    let on_a = a.until(60, "A shows B's request", "akey", |k| !k["requests"].as_array().unwrap().is_empty());
    assert_eq!(on_a["requests"][0]["code"], code.as_str());
    a.reply("approve-device");
    b.key_ready();
    a.quit();

    // A is off: B lists both, opens both, and the images come from the keeper.
    b.wait_remote_for(20, &["Closed", "Pics"]);
    b.open_remote("Closed");
    b.has_note("note of Closed", 30);
    b.open_remote("Pics");
    b.note_kept("edit from b");
    b.quit();

    let mut a = dev(&w, "a", &[]);
    a.key_ready();
    a.open_local("Pics");
    a.has_note("edit from b", 60);
    a.quit();
}

/// Check 2: two devices that are never on together, two rounds of edits each way.
#[test]
fn devices_never_on_together_see_each_others_edits() {
    let w = world("ds-never");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Doc plain");
    a.wait_online("Doc");
    wait_cards(&w, 1);
    let mut b = add_device(&w, &mut a);
    b.open_remote("Doc");
    b.quit();
    a.quit();
    let mut seen: Vec<String> = vec!["note of Doc".into()];
    for round in 0..2 {
        let mut a = dev(&w, "a", &[]);
        a.key_ready();
        a.open_local("Doc");
        for text in &seen {
            a.has_note(text, 60);
        }
        let text = format!("a{round}");
        a.note_kept(&text);
        seen.push(text);
        a.quit();

        let mut b = dev(&w, "b", &[]);
        b.key_ready();
        b.open_local("Doc");
        for text in &seen {
            b.has_note(text, 60);
        }
        let text = format!("b{round}");
        b.note_kept(&text);
        seen.push(text);
        b.quit();
    }
    let mut a = dev(&w, "a", &[]);
    a.key_ready();
    a.open_local("Doc");
    for text in &seen {
        a.has_note(text, 60);
    }
    a.quit();
}

/// Check 10: the recovery code opens the boards with the first device off; a typo is named.
#[test]
fn recovery_code_adds_a_device_with_the_first_off() {
    let w = world("ds-code");
    let (mut a, code) = first_device(&w);
    a.reply("new-board Doc plain");
    a.wait_online("Doc");
    wait_cards(&w, 1);
    a.quit();

    let mut b = dev(&w, "b", &[]);
    b.until(60, "B asking", "akey", |k| k["state"] == "asking");
    // One character changed.
    let mut chars: Vec<char> = code.chars().collect();
    chars[10] = if chars[10] == '7' { '8' } else { '7' };
    let wrong: String = chars.into_iter().collect();
    // Until the keeper's register is known the core cannot judge a code at all.
    let end = Instant::now() + Duration::from_secs(30);
    let reply = loop {
        let r = b.try_reply(&format!("enter-code {wrong}"));
        if r["message"] != "NotConnected" {
            break r;
        }
        assert!(Instant::now() < end, "register never known: {r}");
        std::thread::sleep(Duration::from_millis(250));
    };
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["message"], "Typo", "{reply}");
    assert_ne!(b.reply("akey")["state"], "ready");
    // Typed the way a person copies it: lower case, groups of four.
    let spaced: Vec<String> = code.to_lowercase().as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
    b.reply(&format!("enter-code {}", spaced.join(" ")));
    b.key_ready();
    b.wait_remote(&["Doc"]);
    b.open_remote("Doc");
    b.has_note("note of Doc", 30);
    b.quit();
}

/// "Not my device": B is refused and lists nothing.
#[test]
fn not_my_device_refuses_and_lists_nothing() {
    let w = world("ds-refuse");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Doc plain");
    a.wait_online("Doc");
    wait_cards(&w, 1);
    let mut b = dev(&w, "b", &[]);
    b.until(60, "B asking", "akey", |k| k["state"] == "asking");
    a.until(60, "A shows B's request", "akey", |k| !k["requests"].as_array().unwrap().is_empty());
    a.reply("refuse-device");
    let refused = b.until(60, "B refused", "akey", |k| k["state"] == "problem");
    assert_eq!(refused["problem"], "Refused", "{refused}");
    assert_eq!(refused["hasRecoveryCode"], false);
    assert!(b.remote_titles().is_empty(), "a refused device lists nothing");
    b.quit();
    a.quit();
}

/// Check 6, short: "online copy too" removes the board for every list; "this device only" leaves the other devices alone.
#[test]
fn delete_online_too_and_device_only() {
    let w = world("ds-delete");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Gone plain");
    a.wait_online("Gone");
    a.reply("new-board Mine plain");
    a.wait_online("Mine");
    wait_cards(&w, 2);
    let mut b = add_device(&w, &mut a);
    b.wait_remote(&["Gone", "Mine"]);
    b.open_remote("Gone");
    b.open_remote("Mine");

    // The online copy goes: A has no "Gone", nobody lists it; B keeps its own copy as a board.
    a.reply("delete-board Gone online");
    a.until(60, "Gone deleted on A", "boards", |v| v["boards"].as_array().unwrap().iter().all(|r| r["title"] != "Gone"));
    b.reply("refresh");
    b.until(60, "Gone off B's list", "remote", |v| v["remote"].as_array().unwrap().iter().all(|r| r["title"] != "Gone"));
    assert!(a.remote_titles().iter().all(|t| t != "Gone"));
    assert!(b.board_row("Gone").is_some(), "B keeps its copy as a board of its own");
    // B learns of it when it looks at the board again, and then says it is only here.
    b.open_local("Gone");
    b.until(60, "Gone is only on B now", "boards", |v| {
        v["boards"].as_array().unwrap().iter().any(|r| r["title"] == "Gone" && r["state"].as_str().is_some_and(|s| s.starts_with("OnlyHere")))
    });

    // This device only: A drops "Mine" for itself; the online copy stays, A does not list it again, B still has it.
    a.reply("delete-board Mine device");
    a.until(60, "Mine deleted on A", "boards", |v| v["boards"].as_array().unwrap().iter().all(|r| r["title"] != "Mine"));
    a.quit();
    // Both devices used the account's 6 lists a minute (`Mine`) a moment ago; a list asked now would be refused.
    std::thread::sleep(Duration::from_secs(35));
    let mut a = dev(&w, "a", &[]);
    a.key_ready();
    a.until(60, "list answered", "remote", |v| v["enabled"] == true && v["counts"].is_object());
    assert!(a.remote_titles().is_empty(), "removed from this device only: not offered again");
    assert_eq!(a.reply("remote")["hidden"], 1);
    assert!(b.board_row("Mine").is_some_and(|r| r["state"] == "Online"), "B still has Mine online");
    b.quit();
    a.quit();
}

/// Check 4: A stops sharing; B, starting later, does not bring the board back online.
#[test]
fn stop_sharing_is_not_undone_by_the_other_device() {
    let w = world("ds-stop");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Shared plain");
    a.wait_online("Shared");
    wait_cards(&w, 1);
    let mut b = add_device(&w, &mut a);
    b.open_remote("Shared");
    b.wait_online("Shared");
    b.quit();

    a.open_local("Shared");
    a.reply("stop-sharing Shared");
    a.until(60, "stopped on A", "boards", |v| v["boards"][0]["state"].as_str().is_some_and(|s| s.contains("Stopped")));
    // The `off` record must be at the keeper before A leaves.
    let end = Instant::now() + Duration::from_secs(30);
    while !w.keeper.ls().contains("off") && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(250));
    }
    let before = w.keeper.ls();
    a.quit();

    let mut b = dev(&w, "b", &[]);
    b.key_ready();
    b.open_local("Shared");
    b.until(60, "B knows it was stopped", "boards", |v| v["boards"][0]["state"].as_str().is_some_and(|s| s.contains("Stopped")));
    std::thread::sleep(Duration::from_secs(8));
    let row = b.board_row("Shared").unwrap();
    assert!(row["state"].as_str().unwrap().contains("Stopped"), "{row}");
    assert_eq!(w.keeper.ls(), before, "B did not found a new online copy");
    assert!(b.remote_titles().is_empty());
    b.quit();
}

/// A start whose sign-in has no ID token still signs in at the keeper (`AccountResume`) and lists the boards.
#[test]
fn resume_without_a_token_lists_boards() {
    let w = world("ds-resume");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Doc plain");
    a.wait_online("Doc");
    wait_cards(&w, 1);
    let b = add_device(&w, &mut a);
    b.quit();
    a.quit();

    let mut b = dev(&w, "b", &["--no-token"]);
    b.key_ready();
    b.wait_remote(&["Doc"]);
    b.open_remote("Doc");
    b.has_note("note of Doc", 30);
    b.quit();
}

/// A brand-new install has no board: the keeper's `Hello` reaches it on the account's connection.
#[test]
fn fresh_device_without_a_board_learns_devsync_support() {
    let w = world("ds-fresh");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Doc plain");
    a.wait_online("Doc");
    wait_cards(&w, 1);
    let mut b = dev(&w, "b", &[]);
    let asking = b.until(60, "B asking", "akey", |k| k["state"] == "asking");
    a.until(60, "A shows the request", "akey", |k| !k["requests"].as_array().unwrap().is_empty());
    assert_eq!(a.reply("akey")["requests"][0]["code"], asking["code"]);
    a.reply("approve-device");
    b.key_ready();
    b.wait_remote(&["Doc"]);
    b.quit();
    a.quit();
}

/// Check 1, the images: B opens "Pics" with A off and every image of the board arrives from the keeper.
#[test]
fn images_reach_a_new_device_with_the_first_off() {
    let w = world("ds-images");
    let (mut a, _) = first_device(&w);
    a.reply("new-board Pics");
    let total = a.state()["blobs"]["total"].as_u64().unwrap();
    assert!(total > 0);
    a.wait_online("Pics");
    wait_cards(&w, 1);
    a.wait_kept("images and record on the keeper");
    let mut b = add_device(&w, &mut a);
    a.quit();
    b.open_remote("Pics");
    b.state_until(60, "images of Pics", |s| s["blobs"]["total"].as_u64() == Some(total) && s["blobs"]["have"].as_u64() == Some(total));
    b.quit();
}
