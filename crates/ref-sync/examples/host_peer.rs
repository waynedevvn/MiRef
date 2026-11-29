//! Native test host peer for browser (`wasm-bindgen-test`) sync verification.
//!
//! Usage: `host_peer <relay-url> <ready-file>`
//!
//! Joins a test board on the given relay, announces a deterministic 3 MiB blob,
//! answers `DocHello` with a deterministic 1 MiB document frame, and streams
//! `LiveFrame` datagrams once a peer joins.
//!
//! It also asks for a second deterministic 3 MiB blob (`UP_HASH`, or the hash in
//! `$HOST_PEER_WANT`) that the browser serves. When that blob arrives it hashes the
//! file on disk and sends the doc frame `blob-ok:<blake3>` to the board.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    use ref_sync::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const BOARD: &str = "web-sync-test";

    struct Store(PathBuf);

    impl BlobStore for Store {
        fn path(&self, board: &str, hash: &str) -> PathBuf {
            self.0.join(board).join(hash)
        }
        fn has(&self, board: &str, hash: &str) -> bool {
            self.path(board, hash).is_file()
        }
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let relay_url = args.first().expect("usage: host_peer <relay-url> <ready-file>").clone();
    let ready_file = PathBuf::from(args.get(1).expect("usage: host_peer <relay-url> <ready-file>"));

    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ref-sync-host-peer-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&root).unwrap();

    // Deterministic 1 MiB document and 3 MiB blob.
    let doc: Vec<u8> = (0..1024 * 1024u32).map(|i| ((i.wrapping_mul(31).wrapping_add(7)) % 251) as u8).collect();
    let blob: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| ((i.wrapping_mul(13).wrapping_add(3)) % 251) as u8).collect();
    let doc_hash = blake3::hash(&doc).to_hex().to_string();
    let blob_hash = blake3::hash(&blob).to_hex().to_string();
    let up_hash = std::env::var("HOST_PEER_WANT").unwrap_or_else(|_| blake3::hash(&up_blob()).to_hex().to_string());

    let blobs = Arc::new(Store(root.join("blobs")));
    let blob_path = blobs.path(BOARD, &blob_hash);
    fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
    fs::write(&blob_path, &blob).unwrap();

    let cfg = SyncConfig {
        key_path: root.join("node.key"),
        relay_url: Some(relay_url),
        user: UserInfo { user_id: "host".into(), name: "HostPeer".into(), color: [10, 120, 220] },
        blobs: blobs.clone(),
    };
    let (handle, rx) = start_without_beacon(cfg).expect("start host_peer");

    // A custom relay is in the ticket from the start; the node is reachable there within ~0.5 s.
    assert!(ticket_relay_url(&handle.ticket()).is_some(), "host_peer ticket has no relay URL");

    handle.join(BOARD, b"host-v1".to_vec(), vec![]);
    handle.have_blobs(BOARD, vec![blob_hash.clone()]);
    handle.want_blobs(BOARD, vec![up_hash.clone()]);

    let ticket = handle.ticket();
    let ready_body = format!(
        "TICKET={ticket}\nNODE={}\nBOARD={BOARD}\nDOC_HASH={doc_hash}\nBLOB_HASH={blob_hash}\nUP_HASH={up_hash}\n",
        handle.node_id()
    );
    let tmp = ready_file.with_extension("tmp");
    fs::write(&tmp, &ready_body).unwrap();
    fs::rename(&tmp, &ready_file).unwrap();
    eprintln!("host_peer ready: node={} blob={blob_hash} doc={doc_hash}", handle.node_id());

    let tag = blake3::hash(format!("miref-board:{BOARD}").as_bytes());
    let mut seq: u16 = 1;
    let mut peers_up = 0usize;
    let mut last_live = Instant::now();

    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(SyncEvent::PeerUp { board, node, user }) => {
                eprintln!("host_peer: peer up board={board} node={node} user={}", user.name);
                peers_up += 1;
            }
            Ok(SyncEvent::PeerDown { board, node }) => {
                eprintln!("host_peer: peer down board={board} node={node}");
                peers_up = peers_up.saturating_sub(1);
            }
            Ok(SyncEvent::DocHello { board, node, version }) => {
                eprintln!("host_peer: doc hello from {node} ({} bytes), sending 1 MiB doc", version.len());
                handle.send_doc_to(&board, &node, doc.clone());
            }
            Ok(SyncEvent::BlobReady { board, hash }) if hash == up_hash => {
                let got = fs::read(blobs.path(&board, &hash)).map(|b| blake3::hash(&b).to_hex().to_string());
                let got = got.unwrap_or_else(|e| format!("unreadable: {e}"));
                eprintln!("host_peer: fetched {hash} from the browser, blake3 on disk {got}");
                handle.send_doc(&board, format!("blob-ok:{got}").into_bytes());
            }
            Ok(SyncEvent::Error(e)) => eprintln!("host_peer error: {e}"),
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if peers_up > 0 && last_live.elapsed() >= Duration::from_millis(50) {
            last_live = Instant::now();
            let mut frame = vec![0x11, tag.as_bytes()[0], tag.as_bytes()[1], 1, (seq & 0xff) as u8, (seq >> 8) as u8];
            frame.extend(42.5f32.to_le_bytes());
            frame.extend((-13.25f32).to_le_bytes());
            seq = seq.wrapping_add(1);
            handle.send_live(BOARD, frame, None);
        }
    }
}

/// The blob the browser test serves (same bytes as `up_blob` in `tests/web.rs`).
#[cfg(not(target_arch = "wasm32"))]
fn up_blob() -> Vec<u8> {
    (0..3 * 1024 * 1024u32).map(|i| ((i.wrapping_mul(17).wrapping_add(5)) % 251) as u8).collect()
}
