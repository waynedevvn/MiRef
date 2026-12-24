#![cfg(not(target_arch = "wasm32"))]

use ref_sync::*;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Store(PathBuf);

impl BlobStore for Store {
    fn path(&self, board: &str, hash: &str) -> PathBuf {
        self.0.join(board).join(hash)
    }
    fn has(&self, board: &str, hash: &str) -> bool {
        self.path(board, hash).is_file()
    }
}

fn cfg(tag: &str) -> SyncConfig {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ref-sync-{tag}-{n}"));
    fs::create_dir_all(&root).unwrap();
    SyncConfig {
        key_path: root.join("key"),
        relay_url: None,
        user: UserInfo { user_id: tag.into(), name: tag.into(), color: [1, 2, 3] },
        blobs: Arc::new(Store(root.join("blobs"))),
    }
}

/// Wait for the first event matching `f` (other events are skipped).
fn wait<T>(rx: &Receiver<SyncEvent>, secs: u64, f: impl Fn(&SyncEvent) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(e) = rx.recv_timeout(left)
            && let Some(t) = f(&e)
        {
            return t;
        }
    }
    panic!("event not received");
}

#[test]
#[ignore = "needs real network sockets (run outside the sandbox)"]
fn two_nodes_exchange_doc_presence_and_blob() {
    let (a_cfg, b_cfg) = (cfg("a"), cfg("b"));
    let (a, arx) = start(a_cfg.clone()).unwrap();
    let (b, brx) = start(b_cfg.clone()).unwrap();
    let board = "board-test";

    // A has a 5 MB blob and announces it; B already holds the first 1 MB of it
    let data: Vec<u8> = (0..5 * 1024 * 1024u32).map(|i| (i * 7 % 251) as u8).collect();
    let hash = blake3::hash(&data).to_hex().to_string();
    let ap = a_cfg.blobs.path(board, &hash);
    fs::create_dir_all(ap.parent().unwrap()).unwrap();
    fs::write(&ap, &data).unwrap();
    let bp = b_cfg.blobs.path(board, &hash);
    fs::create_dir_all(bp.parent().unwrap()).unwrap();
    fs::write(format!("{}.part", bp.display()), &data[..1024 * 1024]).unwrap();

    a.join(board, vec![9], vec![]);
    a.have_blobs(board, vec![hash.clone()]);
    b.join(board, vec![1, 2, 3], vec![a.ticket()]);

    wait(&brx, 20, |e| matches!(e, SyncEvent::PeerUp { board: x, user, .. } if x == board && user.name == "a").then_some(()));
    let from = wait(&arx, 10, |e| match e {
        SyncEvent::DocHello { node, version, .. } if version == &vec![1, 2, 3] => Some(node.clone()),
        _ => None,
    });
    assert_eq!(from, b.node_id());
    wait(&brx, 10, |e| matches!(e, SyncEvent::DocHello { version, .. } if version == &vec![9]).then_some(()));

    a.send_doc(board, b"hello".to_vec());
    wait(&brx, 10, |e| matches!(e, SyncEvent::DocUpdate { bytes, .. } if bytes == b"hello").then_some(()));
    b.send_doc_to(board, &a.node_id(), b"back".to_vec());
    wait(&arx, 10, |e| matches!(e, SyncEvent::DocUpdate { bytes, .. } if bytes == b"back").then_some(()));

    let p = Presence {
        user: a_cfg.user.clone(),
        cursor: Some([1.0, 2.0]),
        drag_rect: None,
        selection: vec!["x".into()],
        viewport: [0.0; 4],
        live: vec![],
    };
    a.send_presence(board, p.clone());
    wait(&brx, 10, |e| matches!(e, SyncEvent::Presence { presence, .. } if presence == &p).then_some(()));

    b.want_blobs(board, vec![hash.clone()]);
    let first = wait(&brx, 30, |e| match e {
        SyncEvent::BlobProgress { hash: h, done, total, .. } if h == &hash => Some((*done, *total)),
        _ => None,
    });
    assert_eq!(first, (1024 * 1024, data.len() as u64), "download resumes from the partial file");
    wait(&brx, 30, |e| matches!(e, SyncEvent::BlobReady { hash: h, .. } if h == &hash).then_some(()));
    assert_eq!(blake3::hash(&fs::read(&bp).unwrap()).to_hex().as_str(), hash);
    assert!(!PathBuf::from(format!("{}.part", bp.display())).exists());

    // A hears, once, that B has read the whole blob (a local event, nothing on the wire).
    let served = wait(&arx, 10, |e| match e {
        SyncEvent::BlobServed { board: x, hash: h, node } if x == board && h == &hash => Some(node.clone()),
        _ => None,
    });
    assert_eq!(served, b.node_id());
    let end = Instant::now() + Duration::from_secs(1);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(e) = arx.recv_timeout(left) {
            assert!(!matches!(e, SyncEvent::BlobServed { .. }), "BlobServed raised twice: {e:?}");
        }
    }
}

#[test]
#[ignore = "needs real network sockets (run outside the sandbox)"]
fn live_drag_frames_arrive_as_datagrams() {
    let (a, _arx) = start(cfg("live-a")).unwrap();
    let (b, brx) = start(cfg("live-b")).unwrap();
    let board = "board-live";
    a.join(board, vec![9], vec![]);
    b.join(board, vec![1], vec![a.ticket()]);
    wait(&brx, 20, |e| matches!(e, SyncEvent::DocHello { board: x, .. } if x == board).then_some(()));

    let tag = blake3::hash(format!("miref-board:{board}").as_bytes());
    let mut frame = vec![0x11, tag.as_bytes()[0], tag.as_bytes()[1], 1, 1, 0];
    frame.extend(12.5f32.to_le_bytes());
    frame.extend((-3.0f32).to_le_bytes());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        a.send_live(board, frame.clone(), None);
        if let Ok(SyncEvent::LiveFrame { board: got, node, bytes }) = brx.recv_timeout(Duration::from_millis(50)) {
            assert_eq!((got.as_str(), node, bytes), (board, a.node_id(), frame));
            return;
        }
        assert!(Instant::now() < end, "live frame not received");
    }
}

#[test]
#[ignore = "needs local UDP sockets (run outside the sandbox)"]
fn live_frames_skip_a_peer_looking_elsewhere_but_the_end_arrives() {
    let (a_cfg, b_cfg) = (cfg("view-a"), cfg("view-b"));
    let user = b_cfg.user.clone();
    let (a, arx) = start(a_cfg).unwrap();
    let (b, brx) = start(b_cfg).unwrap();
    let board = "board-view";
    a.join(board, vec![9], vec![]);
    b.join(board, vec![1], vec![a.ticket()]);
    wait(&brx, 20, |e| matches!(e, SyncEvent::DocHello { board: x, .. } if x == board).then_some(()));
    let far = Presence { user, cursor: None, drag_rect: None, selection: vec![], viewport: [90_000.0, 90_000.0, 1000.0, 1000.0], live: vec![] };
    b.send_presence(board, far.clone());
    wait(&arx, 10, |e| matches!(e, SyncEvent::Presence { presence, .. } if presence == &far).then_some(()));

    let tag = blake3::hash(format!("miref-board:{board}").as_bytes());
    let frame = |head: u8, seq: u8| {
        let mut f = vec![head, tag.as_bytes()[0], tag.as_bytes()[1], 1, seq, 0];
        f.extend(1f32.to_le_bytes());
        f.extend(2f32.to_le_bytes());
        f
    };
    let area = Some([0.0, 0.0, 200.0, 200.0]);
    for seq in 0..10 {
        a.send_live(board, frame(0x11, seq), area);
        std::thread::sleep(Duration::from_millis(20));
    }
    let end = frame(0x13, 10);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        a.send_live(board, end.clone(), area);
        if let Ok(SyncEvent::LiveFrame { bytes, .. }) = brx.recv_timeout(Duration::from_millis(50)) {
            assert_eq!(bytes, end, "a move frame reached a peer looking elsewhere");
            return;
        }
        assert!(Instant::now() < until, "end frame not received");
    }
}

#[test]
#[ignore = "needs LAN broadcast/multicast (run outside the sandbox)"]
fn lan_discovery_finds_board_peer() {
    let (a, _arx) = start(cfg("la")).unwrap();
    let (b, brx) = start(cfg("lb")).unwrap();
    let (c, crx) = start(cfg("lc")).unwrap();
    a.join("lan-board", vec![], vec![]);
    b.join("lan-board", vec![], vec![]);
    c.join("other-board", vec![], vec![]);
    let node = wait(&brx, 20, |e| match e {
        SyncEvent::PeerUp { board, node, .. } if board == "lan-board" => Some(node.clone()),
        _ => None,
    });
    assert_eq!(node, a.node_id());
    assert!(crx.recv_timeout(Duration::from_secs(2)).is_err(), "a node on another board sees nobody");
}

#[test]
#[ignore = "needs real network sockets (run outside the sandbox)"]
fn two_nodes_connect_via_ticket_without_beacon_and_exchange_doc() {
    let (a, arx) = start_without_beacon(cfg("nobcn-a")).unwrap();
    let (b, brx) = start_without_beacon(cfg("nobcn-b")).unwrap();
    let board = "board-ticket-only";

    // Owner denies everyone initially; uninvited peer sees PeerSeen/Access only, never DocHello/DocUpdate.
    a.set_allowed(board, Some(vec![]));
    a.join(board, vec![1], vec![]);
    b.join(board, vec![2], vec![a.ticket()]);
    wait(&arx, 15, |e| matches!(e, SyncEvent::PeerSeen { board: x, node } if x == board && node == &b.node_id()).then_some(()));
    // The guest may see the owner (PeerSeen) so it can ask for access, but never board data.
    while let Ok(e) = brx.recv_timeout(Duration::from_millis(400)) {
        assert!(!matches!(e, SyncEvent::DocHello { .. } | SyncEvent::DocUpdate { .. }), "uninvited peer got {e:?}");
    }

    // Once admitted via set_allowed, both sides confirm PeerUp and exchange doc updates without any beacon.
    a.set_allowed(board, Some(vec![b.node_id()]));
    wait(&brx, 15, |e| matches!(e, SyncEvent::PeerUp { board: x, node, .. } if x == board && node == &a.node_id()).then_some(()));
    wait(&arx, 15, |e| matches!(e, SyncEvent::PeerUp { board: x, node, .. } if x == board && node == &b.node_id()).then_some(()));
    a.send_doc(board, b"internet-edit-a".to_vec());
    wait(&brx, 10, |e| matches!(e, SyncEvent::DocUpdate { board: x, bytes, .. } if x == board && bytes == b"internet-edit-a").then_some(()));
    b.send_doc_to(board, &a.node_id(), b"internet-edit-b".to_vec());
    wait(&arx, 10, |e| matches!(e, SyncEvent::DocUpdate { board: x, bytes, .. } if x == board && bytes == b"internet-edit-b").then_some(()));

    a.shutdown();
    b.shutdown();
}

#[test]
fn links_round_trip() {
    let l = make_link("abc", Some("ticket"));
    assert_eq!(parse_link(&l).unwrap(), ("abc".into(), Some("ticket".into())));
    assert_eq!(parse_link("miref://board/abc").unwrap(), ("abc".into(), None));
    assert!(parse_link("miref://board/../x").is_err());
}

/// `MIREF_TEST_RELAY=https://relay.miref.e18.us:8443 cargo test -p ref-sync --test it -- --ignored integration::relay`
#[test]
#[ignore = "needs a reachable relay in MIREF_TEST_RELAY"]
fn nodes_meet_through_a_custom_relay() {
    let Ok(relay) = std::env::var("MIREF_TEST_RELAY") else { return };
    let (mut a_cfg, mut b_cfg) = (cfg("relay-a"), cfg("relay-b"));
    a_cfg.relay_url = Some(relay.clone());
    b_cfg.relay_url = Some(relay.clone());
    let (a, _arx) = start(a_cfg).unwrap();
    let (b, brx) = start(b_cfg).unwrap();
    // The ticket names the relay from the start, and `a` is reachable there within ~0.5 s.
    assert!(ticket_relay_url(&a.ticket()).unwrap().starts_with(relay.trim_end_matches('/')));
    let board = "board-relay";
    a.join(board, vec![9], vec![]);
    b.join(board, vec![1], vec![a.ticket()]);
    wait(&brx, 30, |e| matches!(e, SyncEvent::DocHello { board: x, .. } if x == board).then_some(()));
}
