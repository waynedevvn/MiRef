#![cfg(not(target_arch = "wasm32"))]

use iroh::Endpoint;
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use ref_keep::blob::{CIPHER_CHUNK, Decryptor, Encryptor};
use ref_keep::entry::{Entry, KIND_UPDATE};
use ref_keep::record::SignedKeep;
use ref_keep::wire::{
    self as kwire, BlobGetResp, BlobPutResp, BlobReq, FromKeeper, Limits, LinkProof, REASON_BUSY, State, ToKeeper,
};
use ref_sync::{ALPN_KEEP, BlobStore, KeptBlob, SyncConfig, SyncEvent, SyncHandle, UserInfo, start_without_beacon};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc::Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct DirStore(PathBuf);

impl BlobStore for DirStore {
    fn path(&self, board: &str, hash: &str) -> PathBuf {
        self.0.join(board).join(hash)
    }
    fn has(&self, board: &str, hash: &str) -> bool {
        self.path(board, hash).is_file()
    }
}

fn temp_cfg(tag: &str) -> (SyncConfig, PathBuf) {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("ref-sync-keeper-{tag}-{n}-{seq}"));
    fs::create_dir_all(&root).unwrap();
    let blobs = root.join("blobs");
    let cfg = SyncConfig {
        key_path: root.join("key"),
        relay_url: None,
        user: UserInfo { user_id: tag.into(), name: tag.into(), color: [1, 2, 3] },
        blobs: Arc::new(DirStore(blobs.clone())),
    };
    (cfg, blobs)
}

fn wait_event<T>(rx: &Receiver<SyncEvent>, secs: u64, f: impl Fn(&SyncEvent) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(e) = rx.recv_timeout(left)
            && let Some(v) = f(&e)
        {
            return v;
        }
    }
    panic!("expected SyncEvent not received within {secs}s");
}

async fn write_frame<T: serde::Serialize>(s: &mut SendStream, msg: &T) {
    let body = kwire::encode(msg).unwrap();
    s.write_all(&(body.len() as u32).to_be_bytes()).await.unwrap();
    s.write_all(&body).await.unwrap();
}

async fn read_frame<T: serde::de::DeserializeOwned>(r: &mut RecvStream) -> anyhow::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    r.read_exact(&mut body).await?;
    kwire::decode(&body)
}

async fn bind_fake_keeper() -> (Endpoint, String) {
    let ep = Endpoint::builder(presets::Minimal).alpns(vec![ALPN_KEEP.to_vec()]).bind().await.unwrap();
    let port = ep.bound_sockets()[0].port();
    let addr = format!("{}@127.0.0.1:{port}", ep.id());
    (ep, addr)
}

async fn accept_one(ep: &Endpoint) -> Connection {
    ep.accept().await.expect("incoming").accept().unwrap().await.unwrap()
}

fn sample_entry(epoch: u32, tag_byte: u8) -> Entry {
    Entry {
        kind: KIND_UPDATE,
        epoch,
        covers: 0,
        author: [tag_byte; 32],
        salt: [tag_byte; 24],
        ct: vec![tag_byte; 32],
        sig: [tag_byte; 64],
    }
}

fn encrypt_all(key: [u8; 32], id: [u8; 16], plain: &[u8]) -> Vec<u8> {
    let mut enc = Encryptor::new(key, id, plain.len() as u64).unwrap();
    let mut out = Vec::new();
    enc.push(plain, &mut out).unwrap();
    enc.finish(&mut out).unwrap();
    out
}

#[test]
fn without_keeper_open_client_never_dials_keeper() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (ep, addr) = rt.block_on(bind_fake_keeper());
    let (cfg, _blobs) = temp_cfg("no-dial");
    let (handle, _rx) = start_without_beacon(cfg).unwrap();

    // Configure keeper, join a board peer-to-peer, and trigger maintain_keeper via reconnect,
    // but never call keeper_open. Wait longer than the 1 s slow_tick.
    handle.keeper_set(Some(addr));
    handle.join("board-1", vec![1], vec![]);
    let msg = kwire::encode(&ToKeeper::Blobs { keep: [0x11; 16] }).unwrap();
    handle.keeper_send("board-1", msg);
    handle.reconnect();

    let dialed = rt.block_on(async {
        tokio::time::timeout(Duration::from_millis(1300), ep.accept()).await.is_ok()
    });
    assert!(!dialed, "client must never dial the keeper without a keeper_open call");

    handle.shutdown();
    rt.block_on(ep.close());
}

#[test]
fn control_open_entry_send_and_reconnect_with_last_after() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (ep, addr) = rt.block_on(bind_fake_keeper());
    let (cfg, _blobs) = temp_cfg("ctrl");
    let (handle, rx) = start_without_beacon(cfg).unwrap();

    let keep_id = [0x42u8; 16];
    let proof = LinkProof { key: [0xaa; 32], sig: [0xbb; 64] };
    let proof_bytes = kwire::encode(&proof).unwrap();
    let scripted_entry = sample_entry(1, 0x55);
    let client_entry = sample_entry(1, 0x77);
    let sample_rec = SignedKeep { head: b"{}".to_vec(), sig: [0x11; 64], acl: b"{}".to_vec() };

    let (reopen_tx, reopen_rx) = std::sync::mpsc::channel::<ToKeeper>();
    let (rewind_tx, rewind_rx) = std::sync::mpsc::channel::<ToKeeper>();
    let (got_send_tx, got_send_rx) = std::sync::mpsc::channel::<ToKeeper>();
    let scripted_clone = scripted_entry.clone();
    let ep_srv = ep.clone();

    let server = rt.spawn(async move {
        // First connection
        let conn = accept_one(&ep_srv).await;
        let mut s_out = conn.open_uni().await.unwrap();
        let mut s_in = conn.accept_uni().await.unwrap();

        let hello: ToKeeper = read_frame(&mut s_in).await.unwrap();
        assert!(matches!(hello, ToKeeper::Hello { v: 1, .. }));
        let open: ToKeeper = read_frame(&mut s_in).await.unwrap();
        assert_eq!(open, ToKeeper::Open { keep: keep_id, proof: Some(proof.clone()), after: 3 });

        // Push a scripted Entry (seq = 7) to the client -> after becomes 7.
        write_frame(&mut s_out, &FromKeeper::Entry { keep: keep_id, seq: 7, entry: scripted_clone }).await;

        // 1. Contiguous Append Ack (seq = 8 == 7 + 1) advances after to 8.
        let append1: ToKeeper = read_frame(&mut s_in).await.unwrap();
        got_send_tx.send(append1).unwrap();
        write_frame(
            &mut s_out,
            &FromKeeper::Ack { tag: 42, seq: 8, state: State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 8, ..Default::default() } },
        )
        .await;

        // 2. Non-contiguous Append Ack (seq = 10, gap at seq 9) must NOT advance after past 8.
        let append2: ToKeeper = read_frame(&mut s_in).await.unwrap();
        assert!(matches!(append2, ToKeeper::Append { tag: 43, .. }));
        write_frame(
            &mut s_out,
            &FromKeeper::Ack { tag: 43, seq: 10, state: State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 10, ..Default::default() } },
        )
        .await;

        // 3. Put Ack (seq = 9 == 8 + 1, but Put is not an Append) must NOT advance after past 8.
        let put: ToKeeper = read_frame(&mut s_in).await.unwrap();
        assert!(matches!(put, ToKeeper::Put { tag: 44, .. }));
        write_frame(
            &mut s_out,
            &FromKeeper::Ack { tag: 44, seq: 9, state: State { rev: 2, epoch: 1, snap_seq: 1, head_seq: 9, ..Default::default() } },
        )
        .await;

        // Wait until client has read the Acks, then drop.
        let flush_ping: ToKeeper = read_frame(&mut s_in).await.unwrap();
        assert!(matches!(flush_ping, ToKeeper::Blobs { keep } if keep == keep_id));
        conn.close(0u32.into(), b"drop-for-reconnect");

        // Second connection after reconnect
        let conn2 = accept_one(&ep_srv).await;
        let _s_out2 = conn2.open_uni().await.unwrap();
        let mut s_in2 = conn2.accept_uni().await.unwrap();
        let hello2: ToKeeper = read_frame(&mut s_in2).await.unwrap();
        assert!(matches!(hello2, ToKeeper::Hello { v: 1, .. }));
        let open2: ToKeeper = read_frame(&mut s_in2).await.unwrap();
        reopen_tx.send(open2).unwrap();

        // Explicit keeper_open with a lower after (5) must rewind on the wire.
        let rewind: ToKeeper = read_frame(&mut s_in2).await.unwrap();
        rewind_tx.send(rewind).unwrap();
        let _ = read_frame::<ToKeeper>(&mut s_in2).await;
    });

    handle.keeper_set(Some(addr));
    handle.keeper_open("board-1", keep_id, Some(proof_bytes.clone()), 3);

    wait_event(&rx, 10, |e| matches!(e, SyncEvent::KeeperUp { board } if board == "board-1").then_some(()));

    // Scripted Entry arrives as KeeperFrame.
    let got_entry = wait_event(&rx, 10, |e| match e {
        SyncEvent::KeeperFrame { board, bytes } if board == "board-1" => match kwire::decode::<FromKeeper>(bytes).ok()? {
            FromKeeper::Entry { keep, seq, entry } => Some((keep, seq, entry)),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(got_entry, (keep_id, 7, scripted_entry));

    // 1. Contiguous Append (tag = 42 -> Ack seq = 8).
    let append1 = ToKeeper::Append { keep: keep_id, tag: 42, entry: client_entry.clone() };
    handle.keeper_send("board-1", kwire::encode(&append1).unwrap());
    assert_eq!(got_send_rx.recv_timeout(Duration::from_secs(10)).unwrap(), append1);
    let got_ack1 = wait_event(&rx, 10, |e| match e {
        SyncEvent::KeeperFrame { board, bytes } if board == "board-1" => match kwire::decode::<FromKeeper>(bytes).ok()? {
            FromKeeper::Ack { tag: 42, seq, .. } => Some(seq),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(got_ack1, 8);

    // 2. Non-contiguous Append (tag = 43 -> Ack seq = 10, gap at 9).
    let append2 = ToKeeper::Append { keep: keep_id, tag: 43, entry: client_entry };
    handle.keeper_send("board-1", kwire::encode(&append2).unwrap());
    let got_ack2 = wait_event(&rx, 10, |e| match e {
        SyncEvent::KeeperFrame { board, bytes } if board == "board-1" => match kwire::decode::<FromKeeper>(bytes).ok()? {
            FromKeeper::Ack { tag: 43, seq, .. } => Some(seq),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(got_ack2, 10);

    // 3. Put (tag = 44 -> Ack seq = 9).
    let put_msg = ToKeeper::Put { keep: keep_id, tag: 44, record: sample_rec, snapshot: None };
    handle.keeper_send("board-1", kwire::encode(&put_msg).unwrap());
    let got_ack3 = wait_event(&rx, 10, |e| match e {
        SyncEvent::KeeperFrame { board, bytes } if board == "board-1" => match kwire::decode::<FromKeeper>(bytes).ok()? {
            FromKeeper::Ack { tag: 44, seq, .. } => Some(seq),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(got_ack3, 9);

    // Signal server to drop the connection, then verify KeeperDown + reconnect with after = 8.
    handle.keeper_send("board-1", kwire::encode(&ToKeeper::Blobs { keep: keep_id }).unwrap());
    wait_event(&rx, 10, |e| matches!(e, SyncEvent::KeeperDown { board } if board == "board-1").then_some(()));

    let reopen = reopen_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert_eq!(
        reopen,
        ToKeeper::Open { keep: keep_id, proof: Some(LinkProof { key: [0xaa; 32], sig: [0xbb; 64] }), after: 8 }
    );
    wait_event(&rx, 10, |e| matches!(e, SyncEvent::KeeperUp { board } if board == "board-1").then_some(()));

    // Explicit keeper_open with lower after = 5 rewinds on the wire (Finding 1).
    handle.keeper_open("board-1", keep_id, Some(proof_bytes), 5);
    let rewind = rewind_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        rewind,
        ToKeeper::Open { keep: keep_id, proof: Some(LinkProof { key: [0xaa; 32], sig: [0xbb; 64] }), after: 5 }
    );

    handle.shutdown();
    server.abort();
    rt.block_on(ep.close());
}

#[test]
fn blob_upload_resumable_download_and_corrupt_rejection() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (ep, addr) = rt.block_on(bind_fake_keeper());
    let (cfg, blobs_dir) = temp_cfg("blobs");
    let (handle, rx): (SyncHandle, _) = start_without_beacon(cfg).unwrap();

    let board = "board-blobs";
    let keep_id = [0x99u8; 16];

    // 1. Local file to upload (> 3 encrypted chunks).
    let up_plain: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(31) % 251) as u8).collect();
    let up_hash = blake3::hash(&up_plain).to_hex().to_string();
    let up_id = [0x11u8; 16];
    let up_key = [0x22u8; 32];
    let up_path = blobs_dir.join(board).join(&up_hash);
    fs::create_dir_all(up_path.parent().unwrap()).unwrap();
    fs::write(&up_path, &up_plain).unwrap();

    // 2. Remote file to download (cut after 2 chunks + 100 bytes, then resumed).
    let dl_plain: Vec<u8> = (0..210_000u32).map(|i| (i.wrapping_mul(17) % 241) as u8).collect();
    let dl_hash = blake3::hash(&dl_plain).to_hex().to_string();
    let dl_id = [0x33u8; 16];
    let dl_key = [0x44u8; 32];
    let dl_ct = encrypt_all(dl_key, dl_id, &dl_plain);

    // 3. Corrupt remote file (tampered ciphertext byte).
    let bad_plain: Vec<u8> = (0..70_000u32).map(|i| (i.wrapping_mul(13) % 239) as u8).collect();
    let bad_hash = blake3::hash(&bad_plain).to_hex().to_string();
    let bad_id = [0x55u8; 16];
    let bad_key = [0x66u8; 32];
    let mut bad_ct = encrypt_all(bad_key, bad_id, &bad_plain);
    bad_ct[50] ^= 0xff;

    let uploaded: Arc<Mutex<HashMap<[u8; 16], (Vec<u8>, [u8; 32])>>> = Arc::new(Mutex::new(HashMap::new()));
    let resume_offsets: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let uploaded_srv = uploaded.clone();
    let resume_srv = resume_offsets.clone();
    let dl_ct_srv = dl_ct.clone();
    let bad_ct_srv = bad_ct.clone();
    let ep_srv = ep.clone();

    let server = rt.spawn(async move {
        let conn = accept_one(&ep_srv).await;
        // Keep control stream alive.
        let mut s_out = conn.open_uni().await.unwrap();
        let mut s_in = conn.accept_uni().await.unwrap();
        let _ctrl = tokio::spawn(async move {
            let _ = write_frame(&mut s_out, &FromKeeper::Hello { v: 1, caps: vec![], limits: Default::default() }).await;
            while read_frame::<ToKeeper>(&mut s_in).await.is_ok() {}
        });

        let dl_attempts = Arc::new(AtomicUsize::new(0));
        while let Ok((mut send, mut recv)) = conn.accept_bi().await {
            let uploaded = uploaded_srv.clone();
            let resume_offsets = resume_srv.clone();
            let dl_ct = dl_ct_srv.clone();
            let bad_ct = bad_ct_srv.clone();
            let dl_attempts = dl_attempts.clone();
            tokio::spawn(async move {
                let req: BlobReq = read_frame(&mut recv).await.unwrap();
                match req {
                    BlobReq::Put(put) => {
                        write_frame(&mut send, &BlobPutResp::Send { offset: 0 }).await;
                        let bytes = recv.read_to_end(4 * 1024 * 1024).await.unwrap();
                        assert_eq!(bytes.len() as u64, put.total);
                        assert_eq!(*blake3::hash(&bytes).as_bytes(), put.hash);
                        uploaded.lock().unwrap().insert(put.id, (bytes, put.hash));
                        send.finish().unwrap();
                    }
                    BlobReq::Get(get) if get.id == dl_id => {
                        resume_offsets.lock().unwrap().push(get.offset);
                        let attempt = dl_attempts.fetch_add(1, Ordering::SeqCst);
                        write_frame(&mut send, &BlobGetResp::Ok { total: dl_ct.len() as u64, offset: get.offset }).await;
                        if attempt == 0 {
                            // Deliver 2 full chunks + 100 bytes of chunk 2, then end stream early.
                            let cut = 2 * CIPHER_CHUNK + 100;
                            send.write_all(&dl_ct[..cut]).await.unwrap();
                            send.finish().unwrap();
                        } else {
                            send.write_all(&dl_ct[get.offset as usize..]).await.unwrap();
                            send.finish().unwrap();
                        }
                    }
                    BlobReq::Get(get) if get.id == bad_id => {
                        write_frame(&mut send, &BlobGetResp::Ok { total: bad_ct.len() as u64, offset: 0 }).await;
                        send.write_all(&bad_ct).await.unwrap();
                        send.finish().unwrap();
                    }
                    BlobReq::Get(_) => {
                        write_frame(&mut send, &BlobGetResp::Missing).await;
                        send.finish().unwrap();
                    }
                }
            });
        }
    });

    handle.keeper_set(Some(addr));
    handle.keeper_open(board, keep_id, None, 0);
    wait_event(&rx, 10, |e| matches!(e, SyncEvent::KeeperUp { board: b } if b == board).then_some(()));

    // 1. Upload: encrypted bytes arrive, decrypt to up_plain, and KeptBlob carries ct_hash.
    handle.keeper_blobs(
        board,
        vec![KeptBlob { hash: up_hash.clone(), id: up_id, key: up_key, upload: true }],
    );
    let (ok, ct_hash) = wait_event(&rx, 15, |e| match e {
        SyncEvent::KeptBlob { board: b, hash: h, ok, ct_hash } if b == board && h == &up_hash => Some((*ok, *ct_hash)),
        _ => None,
    });
    assert!(ok, "keeper blob upload should succeed");
    let (stored_ct, srv_hash) = uploaded.lock().unwrap().get(&up_id).cloned().expect("uploaded blob");
    assert_eq!(ct_hash, srv_hash);
    assert_eq!(ct_hash, *blake3::hash(&stored_ct).as_bytes());
    let mut dec = Decryptor::new(up_key, up_id, stored_ct.len() as u64).unwrap();
    let mut decrypted = Vec::new();
    dec.push(&stored_ct, &mut decrypted).unwrap();
    dec.finish().unwrap();
    assert_eq!(decrypted, up_plain);

    // 2. Cut download resumes at chunk 2 and ends in BlobReady with exact plaintext.
    handle.keeper_blobs(
        board,
        vec![KeptBlob { hash: dl_hash.clone(), id: dl_id, key: dl_key, upload: false }],
    );
    handle.want_blobs(board, vec![dl_hash.clone()]);
    wait_event(&rx, 15, |e| matches!(e, SyncEvent::BlobReady { board: b, hash: h } if b == board && h == &dl_hash).then_some(()));
    assert_eq!(*resume_offsets.lock().unwrap(), vec![0, (2 * CIPHER_CHUNK) as u64]);
    let dl_path = blobs_dir.join(board).join(&dl_hash);
    assert_eq!(fs::read(&dl_path).unwrap(), dl_plain);
    assert!(!PathBuf::from(format!("{}.part", dl_path.display())).exists());

    // 3. Corrupt download emits Error and never BlobReady.
    handle.keeper_blobs(
        board,
        vec![KeptBlob { hash: bad_hash.clone(), id: bad_id, key: bad_key, upload: false }],
    );
    handle.want_blobs(board, vec![bad_hash.clone()]);
    wait_event(&rx, 15, |e| match e {
        SyncEvent::Error(msg) if msg.contains(&bad_hash[..8]) => Some(()),
        SyncEvent::BlobReady { hash: h, .. } if h == &bad_hash => panic!("corrupt blob must not emit BlobReady"),
        _ => None,
    });
    assert!(!blobs_dir.join(board).join(&bad_hash).exists());

    handle.shutdown();
    server.abort();
    rt.block_on(ep.close());
}

#[test]
fn blob_upload_retries_transient_error_and_stops_on_refused_or_limit() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (ep, addr) = rt.block_on(bind_fake_keeper());
    let (cfg, blobs_dir) = temp_cfg("blob-errors");
    let (handle, rx): (SyncHandle, _) = start_without_beacon(cfg).unwrap();

    let board = "board-err";
    let keep_id = [0x88u8; 16];
    fs::create_dir_all(blobs_dir.join(board)).unwrap();

    // 1. Upload whose first attempt hits a dropped stream, then succeeds on retry after reconnect.
    let retry_plain = b"retry-upload-bytes".to_vec();
    let retry_hash = blake3::hash(&retry_plain).to_hex().to_string();
    let retry_id = [0x01u8; 16];
    fs::write(blobs_dir.join(board).join(&retry_hash), &retry_plain).unwrap();

    // 2. Upload that is explicitly Refused -> KeptBlob { ok: false }, not retried.
    let ref_up_plain = b"refused-upload-bytes".to_vec();
    let ref_up_hash = blake3::hash(&ref_up_plain).to_hex().to_string();
    let ref_up_id = [0x02u8; 16];
    fs::write(blobs_dir.join(board).join(&ref_up_hash), &ref_up_plain).unwrap();

    // 3. Download that is explicitly Refused -> requested only once (removed from downloadable).
    let ref_dl_hash = "d".repeat(64);
    let ref_dl_id = [0x03u8; 16];

    // 4. Download whose declared total exceeds Hello.limits.max_blob_bytes.
    let over_dl_hash = "e".repeat(64);
    let over_dl_id = [0x04u8; 16];

    let retry_attempts = Arc::new(AtomicUsize::new(0));
    let ref_dl_attempts = Arc::new(AtomicUsize::new(0));
    let ref_up_attempts = Arc::new(AtomicUsize::new(0));
    let (ref_dl_tx, ref_dl_rx) = std::sync::mpsc::channel::<()>();
    let retry_srv = retry_attempts.clone();
    let ref_dl_srv = ref_dl_attempts.clone();
    let ref_up_srv = ref_up_attempts.clone();
    let ep_srv = ep.clone();

    let server = rt.spawn(async move {
        let small_limits = Limits { max_blob_bytes: 2048, ..Limits::default() };
        loop {
            let conn = accept_one(&ep_srv).await;
            let mut s_out = conn.open_uni().await.unwrap();
            let mut s_in = conn.accept_uni().await.unwrap();
            let limits = small_limits.clone();
            tokio::spawn(async move {
                let _ = write_frame(&mut s_out, &FromKeeper::Hello { v: 1, caps: vec![], limits }).await;
                while let Ok(msg) = read_frame::<ToKeeper>(&mut s_in).await {
                    if let ToKeeper::Blobs { keep } = msg {
                        let _ = write_frame(&mut s_out, &FromKeeper::Blobs { keep, ids: vec![], more: false }).await;
                    }
                }
            });

            while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                let retry_srv = retry_srv.clone();
                let ref_dl_srv = ref_dl_srv.clone();
                let ref_up_srv = ref_up_srv.clone();
                let ref_dl_tx = ref_dl_tx.clone();
                let conn_c = conn.clone();
                tokio::spawn(async move {
                    let Ok(req) = read_frame::<BlobReq>(&mut recv).await else { return };
                    match req {
                        BlobReq::Put(put) if put.id == retry_id => {
                            let n = retry_srv.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                // Drop connection on first attempt so client reconnects and retries immediately.
                                conn_c.close(0u32.into(), b"transient-drop");
                            } else {
                                write_frame(&mut send, &BlobPutResp::Send { offset: 0 }).await;
                                let bytes = recv.read_to_end(1024 * 1024).await.unwrap();
                                assert_eq!(*blake3::hash(&bytes).as_bytes(), put.hash);
                                send.finish().unwrap();
                            }
                        }
                        BlobReq::Put(put) if put.id == ref_up_id => {
                            ref_up_srv.fetch_add(1, Ordering::SeqCst);
                            write_frame(&mut send, &BlobPutResp::Refused { why: REASON_BUSY }).await;
                            send.finish().unwrap();
                        }
                        BlobReq::Get(get) if get.id == ref_dl_id => {
                            ref_dl_srv.fetch_add(1, Ordering::SeqCst);
                            write_frame(&mut send, &BlobGetResp::Refused { why: REASON_BUSY }).await;
                            send.finish().unwrap();
                            let _ = ref_dl_tx.send(());
                        }
                        BlobReq::Get(get) if get.id == over_dl_id => {
                            write_frame(&mut send, &BlobGetResp::Ok { total: 4096, offset: 0 }).await;
                            send.finish().unwrap();
                        }
                        _ => {}
                    }
                });
            }
        }
    });

    handle.keeper_set(Some(addr));
    handle.keeper_open(board, keep_id, None, 0);
    // Wait for Hello so Hello.limits.max_blob_bytes is installed.
    wait_event(&rx, 10, |e| match e {
        SyncEvent::KeeperFrame { board: b, bytes } if b == board => {
            matches!(kwire::decode::<FromKeeper>(bytes), Ok(FromKeeper::Hello { .. })).then_some(())
        }
        _ => None,
    });

    // 1. Transient upload failure drops conn, retries on reconnect, and succeeds (never emits ok: false).
    handle.keeper_blobs(
        board,
        vec![KeptBlob { hash: retry_hash.clone(), id: retry_id, key: [1; 32], upload: true }],
    );
    wait_event(&rx, 10, |e| matches!(e, SyncEvent::KeeperDown { board: b } if b == board).then_some(()));
    let (mut saw_retry_ok, mut saw_reconnect_hello) = (false, false);
    let deadline = Instant::now() + Duration::from_secs(15);
    while (!saw_retry_ok || !saw_reconnect_hello) && Instant::now() < deadline {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(200)) {
            match e {
                SyncEvent::KeptBlob { board: b, hash: h, ok, .. } if b == board && h == retry_hash => {
                    assert!(ok, "transient upload failure must retry and succeed");
                    saw_retry_ok = true;
                }
                SyncEvent::KeeperFrame { board: b, bytes } if b == board => {
                    if matches!(kwire::decode::<FromKeeper>(&bytes), Ok(FromKeeper::Hello { .. })) {
                        saw_reconnect_hello = true;
                    }
                }
                _ => {}
            }
        }
    }
    assert!(saw_retry_ok, "expected retried upload to succeed");
    assert!(saw_reconnect_hello, "expected Hello on reconnected session");
    assert_eq!(retry_attempts.load(Ordering::SeqCst), 2);

    // 2. Refused upload emits KeptBlob { ok: false } once.
    // 3. Refused download is requested once and removed from downloadable.
    // 4. Oversized download (> Hello.limits.max_blob_bytes) emits Error and never BlobReady.
    handle.keeper_blobs(
        board,
        vec![
            KeptBlob { hash: ref_up_hash.clone(), id: ref_up_id, key: [2; 32], upload: true },
            KeptBlob { hash: ref_dl_hash.clone(), id: ref_dl_id, key: [3; 32], upload: false },
            KeptBlob { hash: over_dl_hash.clone(), id: over_dl_id, key: [4; 32], upload: false },
        ],
    );
    handle.want_blobs(board, vec![ref_dl_hash.clone(), over_dl_hash.clone()]);

    let mut saw_ref_up = false;
    let mut saw_over_err = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while (!saw_ref_up || !saw_over_err) && Instant::now() < deadline {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(200)) {
            match e {
                SyncEvent::KeptBlob { board: b, hash: h, ok, .. } if b == board && h == ref_up_hash => {
                    assert!(!ok);
                    saw_ref_up = true;
                }
                SyncEvent::Error(m) if m.contains(&over_dl_hash[..8]) => {
                    saw_over_err = true;
                }
                SyncEvent::BlobReady { hash: h, .. } if h == over_dl_hash || h == ref_dl_hash => {
                    panic!("refused or oversized blob must not emit BlobReady");
                }
                _ => {}
            }
        }
    }
    assert!(saw_ref_up, "expected KeptBlob(ok=false) for refused upload");
    assert!(saw_over_err, "expected Error for oversized download");
    ref_dl_rx.recv_timeout(Duration::from_secs(10)).expect("expected refused download attempt");
    assert_eq!(ref_up_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(ref_dl_attempts.load(Ordering::SeqCst), 1);

    // Calling want_blobs again for the refused hash must not re-request it from the keeper.
    // Sync with a control-stream round trip so schedule() has definitely run.
    handle.want_blobs(board, vec![ref_dl_hash]);
    handle.keeper_send(board, kwire::encode(&ToKeeper::Blobs { keep: keep_id }).unwrap());
    wait_event(&rx, 10, |e| match e {
        SyncEvent::KeeperFrame { board: b, bytes } if b == board => {
            matches!(kwire::decode::<FromKeeper>(bytes), Ok(FromKeeper::Blobs { .. })).then_some(())
        }
        _ => None,
    });
    assert_eq!(ref_dl_attempts.load(Ordering::SeqCst), 1, "refused download must not be retried");

    handle.shutdown();
    server.abort();
    rt.block_on(ep.close());
}
