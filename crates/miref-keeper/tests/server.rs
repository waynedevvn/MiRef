//! Integration tests for `miref-keeper` network server (plan K4, tests 1-7).
//! Runs an in-process `KeeperServer` and lightweight `ref-keep` clients over direct loopback iroh.

use anyhow::{Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use miref_keeper::account::{AccountConfig, identity_nonce_for_key};
use miref_keeper::admin::{self, BanTarget};
use miref_keeper::limits::{AccountsMode, Founders, Limits};
use miref_keeper::server::{KeeperServer, MAX_KEEPER_FRAME, ServerConfig};
use miref_keeper::store::BoardMeta;
use ref_keep::blob::{Encryptor, blob_id, blob_key};
use ref_keep::entry::{Entry, KIND_SNAPSHOT, KIND_UPDATE, Payload, open_entry, seal_entry};
use ref_keep::keys::{keep_id, keep_salt, prev_keys_seal, seal, seal_vv};
use ref_keep::record::{AccountEntry, Acl, Head, KeeperAddr, NodeEntry, SignedKeep, sign};
use ref_keep::wire::{
    self as kwire, ACCOUNT_NEEDED, ACCOUNT_OFF, BlobGet, BlobGetResp, BlobPassResp, BlobPut, BlobPutResp,
    BlobReq, CardRow, FromKeeper, REASON_BANNED, REASON_NO_WRITE, REASON_NOT_ALLOWED, REASON_NOT_KEPT,
    REASON_OK, REASON_OVER_LIMIT, REASON_SIGN_IN_NEEDED, REASON_STALE_REV, ToKeeper,
};
use ref_keep::{ALPN_KEEP, PROTOCOL_VERSION, encode_hex};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::tempdir;

const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn test_limits() -> Limits {
    Limits { min_disk_free_bytes: 0, ..Limits::default() }
}

fn signing_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn pubkey(sk: &SigningKey) -> [u8; 32] {
    sk.verifying_key().to_bytes()
}

async fn start_server(data_dir: &Path, key_path: &Path, limits: Limits) -> KeeperServer {
    start_server_with_account(data_dir, key_path, limits, None).await
}

async fn start_server_with_account(
    data_dir: &Path,
    key_path: &Path,
    limits: Limits,
    account: Option<AccountConfig>,
) -> KeeperServer {
    KeeperServer::start(ServerConfig {
        data_dir: data_dir.to_path_buf(),
        key_path: key_path.to_path_buf(),
        relay_url: None,
        bind_udp: None,
        limits,
        metrics_addr: None,
        web_blobs: Some(("127.0.0.1:0".parse().unwrap(), "https://example.com/pic".into())),
        account,
        r2: None,
    })
    .await
    .expect("start keeper server")
}

/// Lightweight direct `e18keep/1` client built on `ref-keep` + iroh.
struct TestClient {
    ep: Endpoint,
    conn: Connection,
    tx: SendStream,
    rx: Option<RecvStream>,
}

impl TestClient {
    async fn connect(sk: &SigningKey, addr: EndpointAddr) -> Result<Self> {
        let ep = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&sk.to_bytes()))
            .bind()
            .await?;
        let conn = tokio::time::timeout(IO_TIMEOUT, ep.connect(addr, ALPN_KEEP)).await??;
        let tx = conn.open_uni().await?;
        Ok(Self { ep, conn, tx, rx: None })
    }

    async fn send(&mut self, msg: &ToKeeper) -> Result<()> {
        let body = kwire::encode(msg)?;
        self.tx.write_all(&(body.len() as u32).to_be_bytes()).await?;
        self.tx.write_all(&body).await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<FromKeeper> {
        if self.rx.is_none() {
            let s = tokio::time::timeout(IO_TIMEOUT, self.conn.accept_uni()).await??;
            self.rx = Some(s);
        }
        let rx = self.rx.as_mut().unwrap();
        let mut len = [0u8; 4];
        tokio::time::timeout(IO_TIMEOUT, rx.read_exact(&mut len)).await??;
        let n = u32::from_be_bytes(len);
        if n > MAX_KEEPER_FRAME {
            bail!("frame too large: {n}");
        }
        let mut body = vec![0u8; n as usize];
        tokio::time::timeout(IO_TIMEOUT, rx.read_exact(&mut body)).await??;
        kwire::decode(&body)
    }

    async fn upload_blob(&self, keep: [u8; 16], id: [u8; 16], ct: &[u8]) -> Result<BlobPutResp> {
        let hash = *blake3::hash(ct).as_bytes();
        let (mut send, mut recv) = self.conn.open_bi().await?;
        let req = kwire::encode(&BlobReq::Put(BlobPut {
            keep,
            id,
            total: ct.len() as u64,
            hash,
        }))?;
        send.write_all(&(req.len() as u32).to_be_bytes()).await?;
        send.write_all(&req).await?;

        let resp: BlobPutResp = read_framed(&mut recv).await?;
        if let BlobPutResp::Send { offset } = resp {
            send.write_all(&ct[offset as usize..]).await?;
            send.finish()?;
            // Wait for server to finish its send half (Ok(None)) or reset on error.
            let mut eof = [0u8; 1];
            tokio::time::timeout(IO_TIMEOUT, recv.read(&mut eof)).await??;
        } else {
            let _ = send.finish();
        }
        Ok(resp)
    }

    async fn download_blob(&self, keep: [u8; 16], id: [u8; 16], offset: u64) -> Result<(BlobGetResp, Vec<u8>)> {
        let (mut send, mut recv) = self.conn.open_bi().await?;
        let req = kwire::encode(&BlobReq::Get(BlobGet { keep, id, offset }))?;
        send.write_all(&(req.len() as u32).to_be_bytes()).await?;
        send.write_all(&req).await?;
        send.finish()?;

        let resp: BlobGetResp = read_framed(&mut recv).await?;
        let data = if matches!(resp, BlobGetResp::Ok { .. }) {
            tokio::time::timeout(IO_TIMEOUT, recv.read_to_end(16 * 1024 * 1024)).await??
        } else {
            Vec::new()
        };
        Ok((resp, data))
    }

    /// The web address of `keep`'s blobs.
    async fn blob_pass(&self, keep: [u8; 16]) -> Result<BlobPassResp> {
        let (mut send, mut recv) = self.conn.open_bi().await?;
        let req = kwire::encode(&BlobReq::Pass(keep))?;
        send.write_all(&(req.len() as u32).to_be_bytes()).await?;
        send.write_all(&req).await?;
        send.finish()?;
        read_framed(&mut recv).await
    }

    async fn close(self) {
        self.conn.close(0u32.into(), b"done");
        self.ep.close().await;
    }
}

async fn http_get(addr: SocketAddr, path: &str, more: &str) -> (String, Vec<u8>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: h\r\n{more}\r\n").as_bytes()).await.unwrap();
    let mut all = Vec::new();
    tokio::time::timeout(IO_TIMEOUT, s.read_to_end(&mut all)).await.unwrap().unwrap();
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    (String::from_utf8(all[..end].to_vec()).unwrap(), all.split_off(end))
}

async fn read_framed<T: serde::de::DeserializeOwned>(r: &mut RecvStream) -> Result<T> {
    let mut len = [0u8; 4];
    tokio::time::timeout(IO_TIMEOUT, r.read_exact(&mut len)).await??;
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    tokio::time::timeout(IO_TIMEOUT, r.read_exact(&mut body)).await??;
    kwire::decode(&body)
}

fn make_record(
    board_name: &str,
    founder: &SigningKey,
    keeper_node: [u8; 32],
    rev: u64,
    access_rev: u64,
    epoch: u32,
    bck: &[u8; 32],
    prev_bcks: &[[u8; 32]],
    nodes: &[(&SigningKey, bool)],
) -> ([u8; 16], SignedKeep) {
    let salt = keep_salt(board_name);
    let founder_pk = pubkey(founder);
    let kid = keep_id(&salt, &founder_pk);

    let mut node_entries = Vec::new();
    for (sk, write) in nodes {
        let pk = pubkey(sk);
        let wrap = seal(&pk, &kid, epoch, bck).unwrap();
        node_entries.push(NodeEntry { key: pk, write: *write, comment: false, expires_ms: None, wrap });
    }
    let prev_keys = if prev_bcks.is_empty() {
        Vec::new()
    } else {
        prev_keys_seal(bck, &kid, epoch, prev_bcks)
    };
    let seal_vv_bytes = seal_vv(bck, &kid, epoch, b"vv");

    let head = Head {
        v: 1,
        keep_id: kid,
        salt,
        founder: founder_pk,
        rev,
        access_rev,
        epoch,
        signer: founder_pk,
        signers: vec![founder_pk],
        owners: vec![founder_pk],
        keeper: KeeperAddr { node: keeper_node, relay: "https://relay.example:8443".into() },
        acl_hash: [0u8; 32],
        off: false,
        moved: None, deleted: false,
    };
    let acl = Acl {
        nodes: node_entries,
        links: Vec::new(),
        prev_keys,
        seal_vv: seal_vv_bytes,
        account: None,
    };
    (kid, sign(&head, &acl, founder).unwrap())
}

fn make_entry(
    kid: &[u8; 16],
    kind: u8,
    epoch: u32,
    covers: u64,
    author: &SigningKey,
    bck: &[u8; 32],
    doc: &[u8],
) -> Entry {
    let payload = Payload { node: pubkey(author), name: "tester".into(), doc: doc.to_vec() };
    seal_entry(kid, kind, epoch, covers, bck, &payload, author).unwrap()
}

fn find_bytes_in_dir(dir: &Path, needle: &[u8]) -> Option<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return None;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_bytes_in_dir(&path, needle) {
                return Some(found);
            }
        } else if let Ok(bytes) = fs::read(&path) {
            if bytes.windows(needle.len()).any(|w| w == needle) {
                return Some(path.display().to_string());
            }
        }
    }
    None
}

// ------------------------------------------------------------------ Test 1

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1_founder_registers_appends_and_second_client_receives() {
    let dir = tempdir().unwrap();
    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), test_limits()).await;

    let founder = signing_key(1);
    let guest = signing_key(2);
    let bck = [0x11u8; 32];
    let (kid, rec1) = make_record(
        "board-1",
        &founder,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true), (&guest, true)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"initial-snap");
    let upd = make_entry(&kid, KIND_UPDATE, 1, 0, &founder, &bck, b"hello-from-founder");

    let mut c1 = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    c1.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![] }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Hello { v: 1, .. }));

    // Register board (rev 1 + snapshot).
    c1.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec1, snapshot: Some(snap) })
        .await
        .unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 1, seq: 0, .. }));

    // Founder opens board and appends entry seq 1.
    c1.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Opened { keep, .. } if keep == kid));
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Entry { keep, seq: 0, .. } if keep == kid));

    c1.send(&ToKeeper::Append { keep: kid, tag: 2, entry: upd.clone() }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 2, seq: 1, .. }));

    // Second client opens and receives snapshot + appended entry.
    let mut c2 = TestClient::connect(&guest, server.endpoint_addr()).await.unwrap();
    c2.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c2.recv().await.unwrap(), FromKeeper::Opened { keep, state, .. } if keep == kid && state.head_seq == 1));
    let e0 = match c2.recv().await.unwrap() {
        FromKeeper::Entry { seq: 0, entry, .. } => entry,
        other => panic!("expected snapshot entry 0, got {other:?}"),
    };
    assert_eq!(open_entry(&kid, &bck, &e0).unwrap().doc, b"initial-snap");

    let e1 = match c2.recv().await.unwrap() {
        FromKeeper::Entry { seq: 1, entry, .. } => entry,
        other => panic!("expected update entry 1, got {other:?}"),
    };
    assert_eq!(open_entry(&kid, &bck, &e1).unwrap().doc, b"hello-from-founder");

    // Live fan-out: founder appends seq 2, c2 receives push immediately.
    let upd2 = make_entry(&kid, KIND_UPDATE, 1, 0, &founder, &bck, b"live-push");
    c1.send(&ToKeeper::Append { keep: kid, tag: 3, entry: upd2 }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 3, seq: 2, .. }));
    let pushed = match c2.recv().await.unwrap() {
        FromKeeper::Entry { seq: 2, entry, .. } => entry,
        other => panic!("expected live push seq 2, got {other:?}"),
    };
    assert_eq!(open_entry(&kid, &bck, &pushed).unwrap().doc, b"live-push");

    // Metrics reflect accepted connections, appends, and outbound traffic.
    let m = server.metrics();
    assert_eq!(m.connections_accepted_total(), 2);
    assert_eq!(m.appends_total(), 2);
    // Render at the real clock: bytes sent are bucketed by the current month, so a fixed date fails
    // as soon as the calendar month moves past it.
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let prom = m.render(now_ms);
    assert!(prom.contains("miref_keeper_boards 1\n"));
    assert!(prom.contains("miref_keeper_appends_total 2\n"));
    assert!(!prom.contains("miref_keeper_bytes_sent_month 0\n"));

    c1.close().await;
    c2.close().await;
    server.shutdown().await;
}

// ------------------------------------------------------------------ Test 2

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_2_viewer_append_is_refused_over_the_wire() {
    let dir = tempdir().unwrap();
    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), test_limits()).await;

    let founder = signing_key(10);
    let viewer = signing_key(11);
    let bck = [0x22u8; 32];
    let (kid, rec1) = make_record(
        "board-2",
        &founder,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true), (&viewer, false)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");

    let mut c_owner = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    c_owner
        .send(&ToKeeper::Put { keep: kid, tag: 1, record: rec1, snapshot: Some(snap) })
        .await
        .unwrap();
    assert!(matches!(c_owner.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));

    let mut c_viewer = TestClient::connect(&viewer, server.endpoint_addr()).await.unwrap();
    c_viewer.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c_viewer.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c_viewer.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));

    let bad_upd = make_entry(&kid, KIND_UPDATE, 1, 0, &viewer, &bck, b"illegal-edit");
    c_viewer.send(&ToKeeper::Append { keep: kid, tag: 99, entry: bad_upd }).await.unwrap();
    assert_eq!(
        c_viewer.recv().await.unwrap(),
        FromKeeper::Nack { tag: 99, why: REASON_NO_WRITE }
    );
    assert_eq!(server.metrics().refusals_for(REASON_NO_WRITE), 1);

    c_owner.close().await;
    c_viewer.close().await;
    server.shutdown().await;
}

// ------------------------------------------------------------------ Test 3

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_3_blob_upload_and_download_exact_ciphertext() {
    let dir = tempdir().unwrap();
    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), test_limits()).await;

    let founder = signing_key(20);
    let reader = signing_key(21);
    let bck = [0x33u8; 32];
    let (kid, rec1) = make_record(
        "board-3",
        &founder,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true), (&reader, false)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");

    let mut c_up = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    c_up.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec1, snapshot: Some(snap) })
        .await
        .unwrap();
    assert!(matches!(c_up.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    c_up.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c_up.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c_up.recv().await.unwrap(), FromKeeper::Entry { .. }));

    let mut c_dl = TestClient::connect(&reader, server.endpoint_addr()).await.unwrap();
    c_dl.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c_dl.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c_dl.recv().await.unwrap(), FromKeeper::Entry { .. }));

    // Encrypt a multi-chunk image (> 2 chunks) and upload ciphertext.
    let plain: Vec<u8> = (0..180_000u32).map(|i| (i.wrapping_mul(37) % 251) as u8).collect();
    let file_hash = *blake3::hash(&plain).as_bytes();
    let bid = blob_id(&bck, &file_hash);
    let bkey = blob_key(&bck, &file_hash);
    let mut enc = Encryptor::new(bkey, bid, plain.len() as u64).unwrap();
    let mut ct = Vec::new();
    enc.push(&plain, &mut ct).unwrap();
    enc.finish(&mut ct).unwrap();

    let put_resp = c_up.upload_blob(kid, bid, &ct).await.unwrap();
    assert_eq!(put_resp, BlobPutResp::Send { offset: 0 });

    // Reader receives push notification of the new blob id + hash prefix.
    let ct_hash = *blake3::hash(&ct).as_bytes();
    let expected_prefix: [u8; 8] = ct_hash[..8].try_into().unwrap();
    match c_dl.recv().await.unwrap() {
        FromKeeper::Blobs { keep, ids, more } => {
            assert_eq!(keep, kid);
            assert!(!more);
            assert_eq!(ids, vec![(bid, expected_prefix)]);
        }
        other => panic!("expected Blobs arrival push, got {other:?}"),
    }

    // Reader downloads blob and compares ciphertext byte for byte.
    let (get_resp, downloaded) = c_dl.download_blob(kid, bid, 0).await.unwrap();
    assert_eq!(get_resp, BlobGetResp::Ok { total: ct.len() as u64, offset: 0 });
    assert_eq!(downloaded, ct);

    // The same over the web: only somebody who has the board open gets an address, and it opens this board's blobs.
    let c_other = TestClient::connect(&signing_key(22), server.endpoint_addr()).await.unwrap();
    assert_eq!(c_other.blob_pass(kid).await.unwrap(), BlobPassResp::Refused { why: REASON_NOT_ALLOWED });
    let BlobPassResp::Ok { url, ttl_ms } = c_dl.blob_pass(kid).await.unwrap() else { panic!("no address") };
    assert!(ttl_ms >= 60_000);
    // The web server in front takes its own prefix off.
    let path = url.strip_prefix("https://example.com/pic").unwrap();
    let web = server.web_blobs_addr().unwrap();
    let (head, body) = http_get(web, &format!("{path}{}", encode_hex(&bid)), "").await;
    assert!(head.starts_with("HTTP/1.1 200 ") && head.contains(&format!("Content-Length: {}\r\n", ct.len())), "{head}");
    assert_eq!(body, ct);
    let (head, body) = http_get(web, &format!("{path}{}", encode_hex(&bid)), "Range: bytes=70000-\r\n").await;
    assert!(head.starts_with("HTTP/1.1 206 ") && head.contains(&format!("Content-Range: bytes 70000-{}/{}\r\n", ct.len() - 1, ct.len())), "{head}");
    assert_eq!(body, ct[70_000..]);
    let made_up = path.replacen(&path[1..5], "ffff", 1);
    for (path, status) in [
        (format!("{path}{}", "0".repeat(32)), "404"), (format!("{path}../secret"), "404"), (format!("{path}{}/x", encode_hex(&bid)), "404"),
        (format!("{made_up}{}", encode_hex(&bid)), "403"), ("/".into(), "403"),
    ] {
        let (head, body) = http_get(web, &path, "").await;
        assert!(head.starts_with(&format!("HTTP/1.1 {status} ")) && body.is_empty(), "{path}: {head}");
    }

    c_other.close().await;
    c_up.close().await;
    c_dl.close().await;
    server.shutdown().await;
}

// ------------------------------------------------------------------ Test 4

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_4_restart_server_and_catch_up_from_after() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let key_path = dir.path().join("node.key");

    let founder = signing_key(30);
    let guest = signing_key(31);
    let bck = [0x44u8; 32];

    let server1 = start_server(&data_dir, &key_path, test_limits()).await;
    let keeper_node = server1.node_id();
    let (kid, rec1) = make_record(
        "board-4",
        &founder,
        keeper_node,
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true), (&guest, true)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");
    let e1 = make_entry(&kid, KIND_UPDATE, 1, 0, &founder, &bck, b"edit-1");
    let e2 = make_entry(&kid, KIND_UPDATE, 1, 0, &founder, &bck, b"edit-2");

    let mut c1 = TestClient::connect(&founder, server1.endpoint_addr()).await.unwrap();
    c1.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec1, snapshot: Some(snap) })
        .await
        .unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    c1.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));

    c1.send(&ToKeeper::Append { keep: kid, tag: 2, entry: e1 }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 2, seq: 1, .. }));
    c1.send(&ToKeeper::Append { keep: kid, tag: 3, entry: e2 }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 3, seq: 2, .. }));
    c1.close().await;

    // Drop server1 completely and start a brand-new server on the same data folder & key.
    drop(server1);
    let server2 = start_server(&data_dir, &key_path, test_limits()).await;
    assert_eq!(server2.node_id(), keeper_node);

    // Second client catches up from after = 1 -> receives only seq 2.
    let mut c2 = TestClient::connect(&guest, server2.endpoint_addr()).await.unwrap();
    c2.send(&ToKeeper::Open { keep: kid, proof: None, after: 1 }).await.unwrap();
    assert!(matches!(
        c2.recv().await.unwrap(),
        FromKeeper::Opened { keep, state, .. } if keep == kid && state.head_seq == 2
    ));
    match c2.recv().await.unwrap() {
        FromKeeper::Entry { keep, seq, entry } => {
            assert_eq!(keep, kid);
            assert_eq!(seq, 2);
            assert_eq!(open_entry(&kid, &bck, &entry).unwrap().doc, b"edit-2");
        }
        other => panic!("expected catch-up entry 2, got {other:?}"),
    }

    // Confirm no extra entries were sent by following up with a Blobs request.
    c2.send(&ToKeeper::Blobs { keep: kid }).await.unwrap();
    assert!(matches!(c2.recv().await.unwrap(), FromKeeper::Blobs { keep, ids, more: false } if keep == kid && ids.is_empty()));

    c2.close().await;
    server2.shutdown().await;
}

// ------------------------------------------------------------------ Test 5

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_5_ninth_connection_from_same_node_is_refused() {
    let dir = tempdir().unwrap();
    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), test_limits()).await;

    let sk = signing_key(40);
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&sk.to_bytes()))
        .bind()
        .await
        .unwrap();

    // Open 8 connections from the same node id and verify each completes Hello.
    let mut held = Vec::new();
    for _ in 0..8 {
        let conn = tokio::time::timeout(IO_TIMEOUT, ep.connect(server.endpoint_addr(), ALPN_KEEP))
            .await
            .unwrap()
            .unwrap();
        let mut tx = conn.open_uni().await.unwrap();
        let hello = kwire::encode(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![] }).unwrap();
        tx.write_all(&(hello.len() as u32).to_be_bytes()).await.unwrap();
        tx.write_all(&hello).await.unwrap();
        let mut rx = tokio::time::timeout(IO_TIMEOUT, conn.accept_uni()).await.unwrap().unwrap();
        let resp: FromKeeper = read_framed(&mut rx).await.unwrap();
        assert!(matches!(resp, FromKeeper::Hello { .. }));
        held.push((conn, tx, rx));
    }

    // Ninth connection must be refused by the keeper.
    let ninth = ep.connect(server.endpoint_addr(), ALPN_KEEP).await;
    match ninth {
        Err(_) => {}
        Ok(conn) => {
            // Connection accepted at transport layer and immediately closed with REASON_BUSY.
            let closed = tokio::time::timeout(IO_TIMEOUT, conn.closed()).await;
            assert!(closed.is_ok(), "ninth connection must be closed by keeper");
        }
    }
    assert_eq!(server.metrics().connections_open(), 8);

    drop(held);
    ep.close().await;
    server.shutdown().await;
}

// ------------------------------------------------------------------ Test 6

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_6_ban_then_open_answers_refused() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let server = start_server(&data_dir, &dir.path().join("node.key"), test_limits()).await;

    let founder = signing_key(50);
    let guest = signing_key(51);
    let bck = [0x55u8; 32];
    let (kid, rec1) = make_record(
        "board-6",
        &founder,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true), (&guest, true)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");

    let mut c1 = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    c1.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec1, snapshot: Some(snap) })
        .await
        .unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));

    // Ban the board via admin tool on the data folder while the server is running.
    assert!(admin::ban(&data_dir, BanTarget::Board(kid)).unwrap());

    let mut c2 = TestClient::connect(&guest, server.endpoint_addr()).await.unwrap();
    c2.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert_eq!(
        c2.recv().await.unwrap(),
        FromKeeper::Refused { keep: kid, why: REASON_BANNED }
    );

    // Unban board and ban guest node instead -> guest still gets Refused(REASON_BANNED).
    assert!(admin::unban(&data_dir, BanTarget::Board(kid)).unwrap());
    assert!(admin::ban(&data_dir, BanTarget::Node(pubkey(&guest))).unwrap());
    c2.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert_eq!(
        c2.recv().await.unwrap(),
        FromKeeper::Refused { keep: kid, why: REASON_BANNED }
    );

    // Founder (unbanned node on unbanned board) can open normally.
    c1.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Opened { keep, .. } if keep == kid));

    // Admin `ls` sees the board, and `rm` removes it from disk.
    let rows = admin::list_boards(&data_dir).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].keep_id, kid);
    assert!(admin::format_board_list(&rows).contains(&encode_hex(&kid)));

    c1.close().await;
    c2.close().await;
    server.shutdown().await;

    assert!(admin::remove_board(&data_dir, &kid).unwrap());
    assert!(admin::list_boards(&data_dir).unwrap().is_empty());
}

// ------------------------------------------------------------------ Test 7

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_7_reseal_evicts_removed_client_and_wipes_old_epoch_files() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let server = start_server(&data_dir, &dir.path().join("node.key"), test_limits()).await;

    let founder = signing_key(60);
    let removed = signing_key(61);
    let remaining = signing_key(62);
    let bck1 = [0x66u8; 32];
    let bck2 = [0x77u8; 32];

    let (kid, rec1) = make_record(
        "board-7",
        &founder,
        server.node_id(),
        1,
        1,
        1,
        &bck1,
        &[],
        &[(&founder, true), (&removed, true), (&remaining, true)],
    );
    let snap1 = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck1, b"epoch1-snap");
    let upd1 = make_entry(&kid, KIND_UPDATE, 1, 0, &founder, &bck1, b"epoch1-secret-edit");

    let mut c_owner = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    c_owner
        .send(&ToKeeper::Put { keep: kid, tag: 1, record: rec1, snapshot: Some(snap1.clone()) })
        .await
        .unwrap();
    assert!(matches!(c_owner.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    c_owner.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c_owner.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c_owner.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));

    // Both `removed` and `remaining` open the board.
    let mut c_removed = TestClient::connect(&removed, server.endpoint_addr()).await.unwrap();
    c_removed.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c_removed.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c_removed.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));

    let mut c_stay = TestClient::connect(&remaining, server.endpoint_addr()).await.unwrap();
    c_stay.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c_stay.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c_stay.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));

    // Append an epoch-1 entry so a log file exists on disk.
    c_owner.send(&ToKeeper::Append { keep: kid, tag: 2, entry: upd1.clone() }).await.unwrap();
    assert!(matches!(c_owner.recv().await.unwrap(), FromKeeper::Ack { tag: 2, seq: 1, .. }));
    assert!(matches!(c_removed.recv().await.unwrap(), FromKeeper::Entry { seq: 1, .. }));
    assert!(matches!(c_stay.recv().await.unwrap(), FromKeeper::Entry { seq: 1, .. }));

    // Re-seal to epoch 2, removing `removed`.
    let (_, rec2) = make_record(
        "board-7",
        &founder,
        server.node_id(),
        2,
        2,
        2,
        &bck2,
        &[bck1],
        &[(&founder, true), (&remaining, true)],
    );
    let snap2 = make_entry(&kid, KIND_SNAPSHOT, 2, 1, &founder, &bck2, b"epoch2-snap");

    c_owner
        .send(&ToKeeper::Put { keep: kid, tag: 3, record: rec2.clone(), snapshot: Some(snap2) })
        .await
        .unwrap();
    assert!(matches!(
        c_owner.recv().await.unwrap(),
        FromKeeper::Ack { tag: 3, seq: 1, state } if state.epoch == 2 && state.snap_seq == 1
    ));

    // Removed client is evicted for this board; remaining client gets the new Record.
    assert_eq!(
        c_removed.recv().await.unwrap(),
        FromKeeper::Refused { keep: kid, why: REASON_NOT_ALLOWED }
    );
    assert_eq!(
        c_stay.recv().await.unwrap(),
        FromKeeper::Record { keep: kid, record: rec2 }
    );

    // Removed client's next Open (both on the existing connection and a fresh one) is refused.
    c_removed.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert_eq!(
        c_removed.recv().await.unwrap(),
        FromKeeper::Refused { keep: kid, why: REASON_NOT_ALLOWED }
    );
    let mut c_removed2 = TestClient::connect(&removed, server.endpoint_addr()).await.unwrap();
    c_removed2.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert_eq!(
        c_removed2.recv().await.unwrap(),
        FromKeeper::Refused { keep: kid, why: REASON_NOT_ALLOWED }
    );

    // Inspect the data folder: no log segments and no file contains any old-epoch entry bytes.
    let board_dir = data_dir.join("boards").join(encode_hex(&kid));
    for entry in fs::read_dir(&board_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(!name.starts_with("log-"), "old-epoch log segment still on disk: {name}");
        if name.starts_with("snap-") {
            let raw = fs::read(entry.path()).unwrap();
            let stored_snap: Entry = kwire::decode(&raw).unwrap();
            assert_eq!(stored_snap.epoch, 2, "snapshot on disk must be epoch 2");
        }
    }
    assert!(
        find_bytes_in_dir(&board_dir, &snap1.ct).is_none(),
        "epoch-1 snapshot ciphertext still present in data folder"
    );
    assert!(
        find_bytes_in_dir(&board_dir, &upd1.ct).is_none(),
        "epoch-1 update ciphertext still present in data folder"
    );

    c_owner.close().await;
    c_removed.close().await;
    c_removed2.close().await;
    c_stay.close().await;
    server.shutdown().await;
}

// ------------------------------------------------------------------ R1 fixes

/// Found a board on `c` and open it (drains Ack, Opened, snapshot Entry).
async fn found_and_open(c: &mut TestClient, kid: [u8; 16], rec: SignedKeep, snap: Entry) {
    c.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec, snapshot: Some(snap) }).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    open_board(c, kid).await;
}

async fn open_board(c: &mut TestClient, kid: [u8; 16]) {
    c.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));
}

// R1 #1: `rm` while the server runs: the board is gone, nothing is written back, restart works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_8_rm_while_running_does_not_break_restart() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let key_path = dir.path().join("node.key");
    let server = start_server(&data_dir, &key_path, test_limits()).await;
    let founder = signing_key(80);
    let bck = [0x80u8; 32];
    let (kid, rec) = make_record("board-8", &founder, server.node_id(), 1, 1, 1, &bck, &[], &[(&founder, true)]);
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");
    let mut c = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    found_and_open(&mut c, kid, rec, snap).await;

    assert!(admin::remove_board(&data_dir, &kid).unwrap());
    c.send(&ToKeeper::Open { keep: kid, proof: None, after: 0 }).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), FromKeeper::Refused { keep: kid, why: REASON_NOT_KEPT });
    c.close().await;
    server.shutdown().await;

    assert!(!data_dir.join("boards").join(encode_hex(&kid)).exists());
    let restarted = start_server(&data_dir, &key_path, test_limits()).await;
    restarted.shutdown().await;
}

// R1 #7: with two connections from one node, only the connection that opened the board may
// use it, and pushes reach the node's other connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_9_two_connections_of_one_node() {
    let dir = tempdir().unwrap();
    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), test_limits()).await;
    let founder = signing_key(90);
    let bck = [0x90u8; 32];
    let (kid, rec) = make_record("board-9", &founder, server.node_id(), 1, 1, 1, &bck, &[], &[(&founder, true)]);
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");
    let mut a = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    let mut b = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    found_and_open(&mut a, kid, rec, snap).await;

    let e1 = make_entry(&kid, KIND_UPDATE, 1, 0, &founder, &bck, b"one");
    b.send(&ToKeeper::Append { keep: kid, tag: 7, entry: e1.clone() }).await.unwrap();
    assert_eq!(b.recv().await.unwrap(), FromKeeper::Nack { tag: 7, why: REASON_NOT_ALLOWED });

    open_board(&mut b, kid).await;
    a.send(&ToKeeper::Append { keep: kid, tag: 2, entry: e1 }).await.unwrap();
    assert!(matches!(a.recv().await.unwrap(), FromKeeper::Ack { tag: 2, seq: 1, .. }));
    assert!(matches!(b.recv().await.unwrap(), FromKeeper::Entry { seq: 1, .. }));

    a.close().await;
    b.close().await;
    server.shutdown().await;
}

// R1 #4: a length prefix above the limits-based frame cap ends the connection at once
// (no body buffer is sized from it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_10_oversized_frame_prefix_is_refused() {
    let dir = tempdir().unwrap();
    let limits = Limits { max_snapshot_bytes: 1024 * 1024, ..test_limits() };
    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), limits).await;
    let mut c = TestClient::connect(&signing_key(100), server.endpoint_addr()).await.unwrap();
    c.tx.write_all(&(4u32 * 1024 * 1024).to_be_bytes()).await.unwrap();
    c.tx.write_all(b"partial").await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(3), c.conn.closed()).await.is_ok());
    c.close().await;
    server.shutdown().await;
}

// ------------------------------------------------------------------ K12 keeper-accounts

const TEST_CLIENT_ID: &str = "keeper-test-client.apps.googleusercontent.com";
const TEST_KID: &str = "keeper-test-kid";

fn test_rsa_key() -> &'static RsaPrivateKey {
    static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
    KEY.get_or_init(|| RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap())
}

fn write_test_certs(path: &Path) {
    let key = test_rsa_key();
    let jwks = serde_json::json!({
        "keys": [{
            "kid": TEST_KID,
            "kty": "RSA",
            "alg": "RS256",
            "use": "sig",
            "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
            "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
        }]
    });
    fs::write(path, serde_json::to_vec(&jwks).unwrap()).unwrap();
}

fn make_id_token(node: &SigningKey, sub: &str) -> String {
    let key = test_rsa_key();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let claims = serde_json::json!({
        "iss": "https://accounts.google.com",
        "aud": TEST_CLIENT_ID,
        "iat": now - 10,
        "exp": now + 3600,
        "nonce": identity_nonce_for_key(&pubkey(node)),
        "email": format!("{sub}@example.com"),
        "email_verified": true,
        "sub": sub,
    });
    let header = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&serde_json::json!({ "alg": "RS256", "kid": TEST_KID, "typ": "JWT" })).unwrap(),
    );
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
    let msg = format!("{header}.{payload}");
    let digest = Sha256::digest(msg.as_bytes());
    let sig = key.sign(Pkcs1v15Sign::new::<Sha256>(), &digest).unwrap();
    format!("{msg}.{}", URL_SAFE_NO_PAD.encode(sig))
}

fn read_board_meta(data_dir: &Path, kid: &[u8; 16]) -> BoardMeta {
    let path = data_dir.join("boards").join(encode_hex(kid)).join("meta.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

// Plan K12 test 3: `required`: founding without Account gets Nack(sign-in needed); with it, it works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_11_k12_required_founding_needs_sign_in() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let certs_path = dir.path().join("certs.json");
    write_test_certs(&certs_path);

    let founder = signing_key(110);
    let other_founder_only = signing_key(111);
    let mut limits = test_limits();
    limits.accounts = AccountsMode::Required;
    // Founders list is ignored in required mode even if set.
    limits.founders = Some(Founders::from_iter([pubkey(&other_founder_only)]));

    let server = start_server_with_account(
        &data_dir,
        &dir.path().join("node.key"),
        limits,
        Some(AccountConfig {
            client_id: TEST_CLIENT_ID.into(),
            account_key_path: dir.path().join("account.key"),
            certs_path: Some(certs_path),
        }),
    )
    .await;

    let bck = [0xa1u8; 32];
    let (kid, rec) = make_record(
        "acct-board-1",
        &founder,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");

    let mut c = TestClient::connect(&founder, server.endpoint_addr()).await.unwrap();
    c.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![] }).await.unwrap();
    assert!(matches!(
        c.recv().await.unwrap(),
        FromKeeper::Hello { limits, .. } if limits.account == ACCOUNT_NEEDED
    ));

    // Without Account -> Nack(sign-in needed).
    c.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec.clone(), snapshot: Some(snap.clone()) })
        .await
        .unwrap();
    assert_eq!(c.recv().await.unwrap(), FromKeeper::Nack { tag: 1, why: REASON_SIGN_IN_NEEDED });

    // Bad token -> Account { ok: false }, founding still refused.
    c.send(&ToKeeper::Account { token: "not-a-jwt".into() }).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Account { ok: false, .. }));
    c.send(&ToKeeper::Put { keep: kid, tag: 2, record: rec.clone(), snapshot: Some(snap.clone()) })
        .await
        .unwrap();
    assert_eq!(c.recv().await.unwrap(), FromKeeper::Nack { tag: 2, why: REASON_SIGN_IN_NEEDED });

    // Valid token -> Account { ok: true }, founding succeeds and meta.json stores account hash.
    let tok = make_id_token(&founder, "google-sub-founder");
    c.send(&ToKeeper::Account { token: tok }).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });

    c.send(&ToKeeper::Put { keep: kid, tag: 3, record: rec, snapshot: Some(snap) })
        .await
        .unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Ack { tag: 3, seq: 0, .. }));
    assert!(read_board_meta(&data_dir, &kid).account.is_some());

    c.close().await;
    server.shutdown().await;
}

// Plan K12 test 4: the 21st board of one account is refused from a second device of that account;
// a different account still founds one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_12_k12_21st_board_refused_from_second_device_other_account_allowed() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let certs_path = dir.path().join("certs.json");
    write_test_certs(&certs_path);

    let mut limits = test_limits();
    limits.accounts = AccountsMode::Required;
    assert_eq!(limits.max_boards_per_founder, 20);

    let server = start_server_with_account(
        &data_dir,
        &dir.path().join("node.key"),
        limits,
        Some(AccountConfig {
            client_id: TEST_CLIENT_ID.into(),
            account_key_path: dir.path().join("account.key"),
            certs_path: Some(certs_path),
        }),
    )
    .await;

    let alice_dev1 = signing_key(120);
    let alice_dev2 = signing_key(121);
    let bob_dev = signing_key(122);
    let bck = [0xb2u8; 32];

    // Device 1 of Alice founds 20 boards.
    let mut c1 = TestClient::connect(&alice_dev1, server.endpoint_addr()).await.unwrap();
    c1.send(&ToKeeper::Account { token: make_id_token(&alice_dev1, "sub-alice") })
        .await
        .unwrap();
    assert_eq!(c1.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });

    for i in 0..20u32 {
        let (kid, rec) = make_record(
            &format!("alice-board-{i}"),
            &alice_dev1,
            server.node_id(),
            1,
            1,
            1,
            &bck,
            &[],
            &[(&alice_dev1, true)],
        );
        let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &alice_dev1, &bck, b"s");
        c1.send(&ToKeeper::Put { keep: kid, tag: i + 1, record: rec, snapshot: Some(snap) })
            .await
            .unwrap();
        assert!(matches!(c1.recv().await.unwrap(), FromKeeper::Ack { tag, .. } if tag == i + 1));
    }

    // Device 2 of Alice (different node key, same Google sub) tries to found board 21 -> over limit!
    let mut c2 = TestClient::connect(&alice_dev2, server.endpoint_addr()).await.unwrap();
    c2.send(&ToKeeper::Account { token: make_id_token(&alice_dev2, "sub-alice") })
        .await
        .unwrap();
    assert_eq!(c2.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });

    let (kid21, rec21) = make_record(
        "alice-board-21",
        &alice_dev2,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&alice_dev2, true)],
    );
    let snap21 = make_entry(&kid21, KIND_SNAPSHOT, 1, 0, &alice_dev2, &bck, b"s");
    c2.send(&ToKeeper::Put { keep: kid21, tag: 21, record: rec21, snapshot: Some(snap21) })
        .await
        .unwrap();
    assert_eq!(c2.recv().await.unwrap(), FromKeeper::Nack { tag: 21, why: REASON_OVER_LIMIT });

    // Bob (different Google sub) still founds a board.
    let mut c3 = TestClient::connect(&bob_dev, server.endpoint_addr()).await.unwrap();
    c3.send(&ToKeeper::Account { token: make_id_token(&bob_dev, "sub-bob") })
        .await
        .unwrap();
    assert_eq!(c3.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });

    let (kid_bob, rec_bob) = make_record(
        "bob-board-1",
        &bob_dev,
        server.node_id(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&bob_dev, true)],
    );
    let snap_bob = make_entry(&kid_bob, KIND_SNAPSHOT, 1, 0, &bob_dev, &bck, b"s");
    c3.send(&ToKeeper::Put { keep: kid_bob, tag: 1, record: rec_bob, snapshot: Some(snap_bob) })
        .await
        .unwrap();
    assert!(matches!(c3.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));

    c1.close().await;
    c2.close().await;
    c3.close().await;
    server.shutdown().await;
}

// Plan K12 test 5: `off`: Account answers ok: false, founding follows founders list (optional),
// boards counted per device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_13_k12_accounts_off_unchanged() {
    let dir = tempdir().unwrap();
    let founder_a = signing_key(130);
    let founder_b = signing_key(131);
    let bck = [0xc3u8; 32];

    let mut limits = test_limits();
    limits.accounts = AccountsMode::Off;
    limits.max_boards_per_founder = 2;
    limits.founders = Some(Founders::from_iter([pubkey(&founder_a)]));

    let server = start_server(&dir.path().join("data"), &dir.path().join("node.key"), limits).await;

    let mut ca = TestClient::connect(&founder_a, server.endpoint_addr()).await.unwrap();
    ca.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![] }).await.unwrap();
    assert!(matches!(
        ca.recv().await.unwrap(),
        FromKeeper::Hello { limits, .. } if limits.account == ACCOUNT_OFF
    ));

    ca.send(&ToKeeper::Account { token: make_id_token(&founder_a, "sub-a") }).await.unwrap();
    assert!(matches!(ca.recv().await.unwrap(), FromKeeper::Account { ok: false, .. }));

    // Outsider not on founders list is refused.
    let mut cb = TestClient::connect(&founder_b, server.endpoint_addr()).await.unwrap();
    let (kid_b, rec_b) = make_record("b-board", &founder_b, server.node_id(), 1, 1, 1, &bck, &[], &[(&founder_b, true)]);
    let snap_b = make_entry(&kid_b, KIND_SNAPSHOT, 1, 0, &founder_b, &bck, b"s");
    cb.send(&ToKeeper::Put { keep: kid_b, tag: 1, record: rec_b, snapshot: Some(snap_b) }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::Nack { tag: 1, why: REASON_NOT_ALLOWED });

    // Listed founder creates 2 boards, 3rd refused (per device).
    for i in 0..2u32 {
        let (kid, rec) = make_record(&format!("a-board-{i}"), &founder_a, server.node_id(), 1, 1, 1, &bck, &[], &[(&founder_a, true)]);
        let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder_a, &bck, b"s");
        ca.send(&ToKeeper::Put { keep: kid, tag: i + 1, record: rec, snapshot: Some(snap) }).await.unwrap();
        assert!(matches!(ca.recv().await.unwrap(), FromKeeper::Ack { tag, .. } if tag == i + 1));
    }
    let (kid3, rec3) = make_record("a-board-3", &founder_a, server.node_id(), 1, 1, 1, &bck, &[], &[(&founder_a, true)]);
    let snap3 = make_entry(&kid3, KIND_SNAPSHOT, 1, 0, &founder_a, &bck, b"s");
    ca.send(&ToKeeper::Put { keep: kid3, tag: 3, record: rec3, snapshot: Some(snap3) }).await.unwrap();
    assert_eq!(ca.recv().await.unwrap(), FromKeeper::Nack { tag: 3, why: REASON_OVER_LIMIT });

    ca.close().await;
    cb.close().await;
    server.shutdown().await;

    // Owner decision 24/11: without --founders in off mode, any node may found.
    let dir2 = tempdir().unwrap();
    let server2 = start_server(&dir2.path().join("data"), &dir2.path().join("node.key"), test_limits()).await;
    let mut cb2 = TestClient::connect(&founder_b, server2.endpoint_addr()).await.unwrap();
    let (kid_open, rec_open) = make_record("open-board", &founder_b, server2.node_id(), 1, 1, 1, &bck, &[], &[(&founder_b, true)]);
    let snap_open = make_entry(&kid_open, KIND_SNAPSHOT, 1, 0, &founder_b, &bck, b"s");
    cb2.send(&ToKeeper::Put { keep: kid_open, tag: 1, record: rec_open, snapshot: Some(snap_open) }).await.unwrap();
    assert!(matches!(cb2.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    cb2.close().await;
    server2.shutdown().await;
}

// Plan K12 test 6: a board founded without an account is bound when an owner device that has it
// open signs in; a signed-in guest does not bind it; no new images are accepted before binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_14_k12_unbound_board_bound_by_owner_not_guest() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let key_path = dir.path().join("node.key");
    let certs_path = dir.path().join("certs.json");
    write_test_certs(&certs_path);

    let owner = signing_key(140);
    let guest = signing_key(141);
    let bck = [0xd4u8; 32];

    // Step 1: Found a board in `--accounts off` mode (closed test).
    let server_off = start_server(&data_dir, &key_path, test_limits()).await;
    let keeper_node = server_off.node_id();
    let (kid, rec) = make_record(
        "legacy-board",
        &owner,
        keeper_node,
        1,
        1,
        1,
        &bck,
        &[],
        &[(&owner, true), (&guest, true)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &owner, &bck, b"legacy-snap");

    let mut c_init = TestClient::connect(&owner, server_off.endpoint_addr()).await.unwrap();
    c_init.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec, snapshot: Some(snap) }).await.unwrap();
    assert!(matches!(c_init.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    c_init.close().await;
    server_off.shutdown().await;

    assert!(read_board_meta(&data_dir, &kid).account.is_none());

    // Step 2: Restart with `--accounts required`.
    let mut limits = test_limits();
    limits.accounts = AccountsMode::Required;
    let server_req = start_server_with_account(
        &data_dir,
        &key_path,
        limits,
        Some(AccountConfig {
            client_id: TEST_CLIENT_ID.into(),
            account_key_path: dir.path().join("account.key"),
            certs_path: Some(certs_path),
        }),
    )
    .await;

    // Clients open first and send Account after (the order ref-sync + ref-core use).
    // Signed-in guest opens the board: does NOT bind it, and new image upload is refused.
    let mut c_guest = TestClient::connect(&guest, server_req.endpoint_addr()).await.unwrap();
    open_board(&mut c_guest, kid).await;
    c_guest.send(&ToKeeper::Account { token: make_id_token(&guest, "sub-guest") }).await.unwrap();
    assert_eq!(c_guest.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });
    assert!(read_board_meta(&data_dir, &kid).account.is_none());

    let bid = [0x55u8; 16];
    let ct = b"encrypted-image-bytes";
    assert_eq!(
        c_guest.upload_blob(kid, bid, ct).await.unwrap(),
        BlobPutResp::Refused { why: REASON_SIGN_IN_NEEDED }
    );

    // Unsigned owner opens the board: still unbound, new image upload still refused.
    let mut c_owner_anon = TestClient::connect(&owner, server_req.endpoint_addr()).await.unwrap();
    open_board(&mut c_owner_anon, kid).await;
    assert!(read_board_meta(&data_dir, &kid).account.is_none());
    assert_eq!(
        c_owner_anon.upload_blob(kid, bid, ct).await.unwrap(),
        BlobPutResp::Refused { why: REASON_SIGN_IN_NEEDED }
    );
    c_owner_anon.close().await;

    // Signed-in owner opens the board: binds it durably, and new images are now accepted.
    let mut c_owner = TestClient::connect(&owner, server_req.endpoint_addr()).await.unwrap();
    open_board(&mut c_owner, kid).await;
    c_owner.send(&ToKeeper::Account { token: make_id_token(&owner, "sub-owner") }).await.unwrap();
    assert_eq!(c_owner.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });
    assert!(read_board_meta(&data_dir, &kid).account.is_some());

    assert_eq!(
        c_owner.upload_blob(kid, bid, ct).await.unwrap(),
        BlobPutResp::Send { offset: 0 }
    );

    c_guest.close().await;
    c_owner.close().await;
    server_req.shutdown().await;
}

// Plan K12 test 7: the token does not appear in the log output of the test server
// (search for its first 20 characters).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_15_k12_token_never_appears_in_server_logs() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let key_path = dir.path().join("node.key");
    let acct_key_path = dir.path().join("account.key");
    let certs_path = dir.path().join("certs.json");
    let limits_path = dir.path().join("limits.json");
    write_test_certs(&certs_path);
    fs::write(&limits_path, br#"{"min_disk_free_bytes": 0}"#).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_miref-keeper"))
        .args([
            "serve",
            "--data", data_dir.to_str().unwrap(),
            "--key", key_path.to_str().unwrap(),
            "--relay", "none",
            "--limits", limits_path.to_str().unwrap(),
            "--accounts", "required",
            "--client-id", TEST_CLIENT_ID,
            "--account-key", acct_key_path.to_str().unwrap(),
            "--certs", certs_path.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn miref-keeper binary");

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line1 = String::new();
    let mut line2 = String::new();
    reader.read_line(&mut line1).unwrap();
    reader.read_line(&mut line2).unwrap();
    if line1.trim().is_empty() {
        let mut err_text = String::new();
        if let Some(mut err) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut err, &mut err_text);
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("miref-keeper exited before printing node id; stderr: {err_text}");
    }
    let node_id_str = line1.trim();
    let addr_str = line2.trim();
    let ep_id: EndpointId = node_id_str.parse().expect("valid node id");
    let (_, sock_str) = addr_str.split_once('@').expect("node@addr");
    let sock: SocketAddr = sock_str.parse().expect("valid socket addr");
    let endpoint_addr = EndpointAddr::new(ep_id).with_ip_addr(sock);

    let founder = signing_key(150);
    let secret_sub = "secret-google-sub-987654321";
    let valid_token = make_id_token(&founder, secret_sub);
    let mut bad_sig_token = valid_token.clone().into_bytes();
    let last = bad_sig_token.len() - 4;
    bad_sig_token[last] = if bad_sig_token[last] == b'A' { b'B' } else { b'A' };
    let bad_sig_token = String::from_utf8(bad_sig_token).unwrap();
    let malformed_token = "SECRET_MALFORMED_TOKEN_PREFIX_1234567890.payload.sig".to_owned();

    let mut c = TestClient::connect(&founder, endpoint_addr).await.unwrap();
    c.send(&ToKeeper::Account { token: malformed_token.clone() }).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Account { ok: false, .. }));
    c.send(&ToKeeper::Account { token: bad_sig_token.clone() }).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Account { ok: false, .. }));
    c.send(&ToKeeper::Account { token: valid_token.clone() }).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });

    let bck = [0xe5u8; 32];
    let (kid, rec) = make_record(
        "log-check-board",
        &founder,
        *ep_id.as_bytes(),
        1,
        1,
        1,
        &bck,
        &[],
        &[(&founder, true)],
    );
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &founder, &bck, b"snap");
    c.send(&ToKeeper::Put { keep: kid, tag: 1, record: rec, snapshot: Some(snap) }).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Ack { tag: 1, .. }));
    c.close().await;

    // Terminate server cleanly and collect all stdout + stderr.
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    let _ = child.kill();

    let mut rest_stdout = String::new();
    let _ = std::io::Read::read_to_string(&mut reader, &mut rest_stdout);
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut err, &mut stderr);
    }
    let _ = child.wait();

    let all_logs = format!("{line1}{line2}{rest_stdout}{stderr}");
    assert!(!all_logs.contains(&valid_token[..20]), "valid token prefix appeared in server logs");
    assert!(!all_logs.contains(&malformed_token[..20]), "malformed token prefix appeared in server logs");
    assert!(!all_logs.contains(secret_sub), "raw Google sub appeared in server logs");
    assert!(
        find_bytes_in_dir(&data_dir, &valid_token.as_bytes()[..20]).is_none(),
        "token prefix appeared in data folder"
    );
    assert!(
        find_bytes_in_dir(&data_dir, secret_sub.as_bytes()).is_none(),
        "raw Google sub appeared in data folder"
    );
}

// Devsync: a second device of the account lists, opens and updates a board over the wire; the session ends when the
// connection changes account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_16_second_device_of_the_account_reaches_the_board() {
    let dir = tempdir().unwrap();
    let certs_path = dir.path().join("certs.json");
    write_test_certs(&certs_path);
    let limits = Limits { accounts: AccountsMode::Required, ..test_limits() };
    let account = AccountConfig {
        client_id: TEST_CLIENT_ID.into(),
        account_key_path: dir.path().join("account.key"),
        certs_path: Some(certs_path),
    };
    let server =
        start_server_with_account(&dir.path().join("data"), &dir.path().join("node.key"), limits, Some(account)).await;

    let (a, b, bck) = (signing_key(160), signing_key(161), [0xd4u8; 32]);
    let abk = ref_keep::account::board_key(&[0x77; 32], "sync-board");
    let (kid, plain) = make_record("sync-board", &a, server.node_id(), 1, 1, 1, &bck, &[], &[(&a, true)]);
    let (head, mut acl) = ref_keep::record::verify(&plain).unwrap();
    let key = pubkey(&abk);
    acl.account = Some(AccountEntry { key, wrap: seal(&key, &kid, 1, &bck).unwrap() });
    let rec = sign(&head, &acl, &a).unwrap();
    let snap = make_entry(&kid, KIND_SNAPSHOT, 1, 0, &a, &bck, b"snap");
    let ok = FromKeeper::Account { ok: true, why: REASON_OK };

    let mut ca = TestClient::connect(&a, server.endpoint_addr()).await.unwrap();
    ca.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![] }).await.unwrap();
    let hello = ca.recv().await.unwrap();
    assert!(matches!(hello, FromKeeper::Hello { caps, .. } if caps.contains(&ref_keep::account::cap_account())));
    ca.send(&ToKeeper::Account { token: make_id_token(&a, "sub-alice") }).await.unwrap();
    assert_eq!(ca.recv().await.unwrap(), ok);
    found_and_open(&mut ca, kid, rec, snap).await;
    ca.send(&ToKeeper::CardPut { keep: kid, base: 0, rev: 1, card: b"card-1".to_vec() }).await.unwrap();
    assert_eq!(ca.recv().await.unwrap(), FromKeeper::CardAck { keep: kid, why: REASON_OK, rev: 1 });

    let mut cb = TestClient::connect(&b, server.endpoint_addr()).await.unwrap();
    cb.send(&ToKeeper::Mine).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::CardAck { keep: [0; 16], why: REASON_SIGN_IN_NEEDED, rev: 0 });
    cb.send(&ToKeeper::Account { token: make_id_token(&b, "sub-alice") }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), ok);
    cb.send(&ToKeeper::Mine).await.unwrap();
    let cards = vec![CardRow { keep: kid, rev: 1, card: b"card-1".to_vec() }];
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::Mine { cards, more: false, active: 1, off: 0, limit: 20 });

    // The card needs the board open on this connection.
    cb.send(&ToKeeper::CardGet { keep: kid }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::CardAck { keep: kid, why: REASON_NOT_ALLOWED, rev: 0 });
    let proof = kwire::link_proof(&abk, &kid, &pubkey(&b), &server.node_id());
    cb.send(&ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }).await.unwrap();
    assert!(matches!(cb.recv().await.unwrap(), FromKeeper::Opened { .. }));
    assert!(matches!(cb.recv().await.unwrap(), FromKeeper::Entry { seq: 0, .. }));
    cb.send(&ToKeeper::CardGet { keep: kid }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::Card { keep: kid, rev: 1, card: b"card-1".to_vec() });
    cb.send(&ToKeeper::CardPut { keep: kid, base: 0, rev: 2, card: b"late".to_vec() }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::CardAck { keep: kid, why: REASON_STALE_REV, rev: 1 });

    // Another account on the same connection ends the session: A's next edit is not pushed to it.
    cb.send(&ToKeeper::Account { token: make_id_token(&b, "sub-bob") }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), ok);
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::Refused { keep: kid, why: REASON_NOT_ALLOWED });
    let upd = make_entry(&kid, KIND_UPDATE, 1, 0, &a, &bck, b"private");
    ca.send(&ToKeeper::Append { keep: kid, tag: 2, entry: upd }).await.unwrap();
    assert!(matches!(ca.recv().await.unwrap(), FromKeeper::Ack { tag: 2, .. }));
    cb.send(&ToKeeper::Mine).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::Mine { cards: vec![], more: false, active: 0, off: 0, limit: 20 });

    ca.close().await;
    cb.close().await;
    server.shutdown().await;
}

// Devsync: the key register and the add-device relay over the wire; only connections that sent the cap and verified
// the same account see requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_17_add_device_relay_reaches_only_capable_devices_of_the_account() {
    let dir = tempdir().unwrap();
    let certs_path = dir.path().join("certs.json");
    write_test_certs(&certs_path);
    let limits = Limits { accounts: AccountsMode::Required, ..test_limits() };
    let account = AccountConfig {
        client_id: TEST_CLIENT_ID.into(),
        account_key_path: dir.path().join("account.key"),
        certs_path: Some(certs_path),
    };
    let server =
        start_server_with_account(&dir.path().join("data"), &dir.path().join("node.key"), limits, Some(account)).await;
    let ok = FromKeeper::Account { ok: true, why: REASON_OK };
    let cap = ref_keep::cap_device_add();

    async fn join(
        server: &KeeperServer,
        seed: u8,
        sub: &str,
        caps: Vec<[u8; 16]>,
    ) -> (SigningKey, TestClient) {
        let sk = signing_key(seed);
        let mut c = TestClient::connect(&sk, server.endpoint_addr()).await.unwrap();
        c.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps }).await.unwrap();
        assert!(matches!(c.recv().await.unwrap(), FromKeeper::Hello { caps, .. } if caps.contains(&ref_keep::cap_device_add())));
        c.send(&ToKeeper::Account { token: make_id_token(&sk, sub) }).await.unwrap();
        assert_eq!(c.recv().await.unwrap(), FromKeeper::Account { ok: true, why: REASON_OK });
        (sk, c)
    }

    let (a, mut ca) = join(&server, 170, "sub-alice", vec![cap]).await;
    let (_b, mut cb) = join(&server, 171, "sub-alice", vec![cap]).await;
    let (_c, mut cc) = join(&server, 172, "sub-alice", vec![]).await;
    let (_d, mut cd) = join(&server, 173, "sub-carol", vec![cap]).await;
    let id = [0x42u8; 16];

    // The key register: read, set once, a second first-writer loses.
    ca.send(&ToKeeper::KeyReg { base: 0, r#gen: 0, kid: [0; 8] }).await.unwrap();
    assert_eq!(ca.recv().await.unwrap(), FromKeeper::KeyReg { why: REASON_OK, r#gen: 0, kid: [0; 8] });
    ca.send(&ToKeeper::KeyReg { base: 0, r#gen: 1, kid: [5; 8] }).await.unwrap();
    assert_eq!(ca.recv().await.unwrap(), FromKeeper::KeyReg { why: REASON_OK, r#gen: 1, kid: [5; 8] });
    cb.send(&ToKeeper::KeyReg { base: 0, r#gen: 1, kid: [6; 8] }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::KeyReg { why: REASON_STALE_REV, r#gen: 1, kid: [5; 8] });
    // A device that did not send the cap gets no register and no relay.
    cc.send(&ToKeeper::KeyReg { base: 0, r#gen: 0, kid: [0; 8] }).await.unwrap();
    assert_eq!(cc.recv().await.unwrap(), FromKeeper::KeyReg { why: REASON_NOT_ALLOWED, r#gen: 0, kid: [0; 8] });

    // A asks: B hears it; C (no cap) and D (another account) hear nothing, which their next reply proves.
    ca.send(&ToKeeper::DeviceAsk { id, req: b"hello".to_vec() }).await.unwrap();
    assert_eq!(ca.recv().await.unwrap(), FromKeeper::DeviceAck { id, why: REASON_OK, left_ms: ref_keep::DEVICE_ASK_TTL_MS });
    assert_eq!(
        cb.recv().await.unwrap(),
        FromKeeper::DeviceAsk { id, node: pubkey(&a), req: b"hello".to_vec(), left_ms: ref_keep::DEVICE_ASK_TTL_MS }
    );
    for c in [&mut cc, &mut cd] {
        c.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![cap] }).await.unwrap();
        assert!(matches!(c.recv().await.unwrap(), FromKeeper::Hello { .. }));
    }
    // D cannot answer another account's request.
    cd.send(&ToKeeper::DeviceAnswer { id, ans: b"x".to_vec() }).await.unwrap();
    assert_eq!(cd.recv().await.unwrap(), FromKeeper::DeviceAck { id, why: REASON_NOT_KEPT, left_ms: 0 });

    // B answers: A gets the answer, B is acked and told the request is gone.
    cb.send(&ToKeeper::DeviceAnswer { id, ans: b"sealed".to_vec() }).await.unwrap();
    let mut got = vec![cb.recv().await.unwrap(), cb.recv().await.unwrap()];
    got.sort_by_key(|m| matches!(m, FromKeeper::DeviceGone { .. }));
    assert_eq!(got[0], FromKeeper::DeviceAck { id, why: REASON_OK, left_ms: 0 });
    assert_eq!(got[1], FromKeeper::DeviceGone { id });
    assert!(matches!(ca.recv().await.unwrap(), FromKeeper::DeviceAnswer { id: i, ans, .. } if i == id && ans == b"sealed"));
    cb.send(&ToKeeper::DeviceAnswer { id, ans: b"again".to_vec() }).await.unwrap();
    assert_eq!(cb.recv().await.unwrap(), FromKeeper::DeviceAck { id, why: REASON_NOT_KEPT, left_ms: 0 });

    // A new device that signs in while a request is open gets it right after its Account.
    let id2 = [0x43u8; 16];
    ca.send(&ToKeeper::DeviceAsk { id: id2, req: b"again".to_vec() }).await.unwrap();
    assert!(matches!(ca.recv().await.unwrap(), FromKeeper::DeviceAck { why: REASON_OK, .. }));
    let f = signing_key(174);
    let mut cf = TestClient::connect(&f, server.endpoint_addr()).await.unwrap();
    cf.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![cap] }).await.unwrap();
    assert!(matches!(cf.recv().await.unwrap(), FromKeeper::Hello { .. }));
    cf.send(&ToKeeper::Account { token: make_id_token(&f, "sub-alice") }).await.unwrap();
    assert_eq!(cf.recv().await.unwrap(), ok);
    assert!(matches!(cf.recv().await.unwrap(), FromKeeper::DeviceAsk { id: i, req, .. } if i == id2 && req == b"again"));

    // Nothing of it is in the data folder.
    assert!(find_bytes_in_dir(&dir.path().join("data"), b"sealed").is_none());
    assert!(find_bytes_in_dir(&dir.path().join("data"), b"again").is_none());

    for c in [ca, cb, cc, cd, cf] {
        c.close().await;
    }
    server.shutdown().await;
}

#[tokio::test]
async fn test_18_a_device_that_showed_a_token_signs_in_without_one_until_it_signs_out() {
    let dir = tempdir().unwrap();
    let certs_path = dir.path().join("certs.json");
    write_test_certs(&certs_path);
    let limits = Limits { accounts: AccountsMode::Required, ..test_limits() };
    let account = AccountConfig {
        client_id: TEST_CLIENT_ID.into(),
        account_key_path: dir.path().join("account.key"),
        certs_path: Some(certs_path),
    };
    let server =
        start_server_with_account(&dir.path().join("data"), &dir.path().join("node.key"), limits, Some(account)).await;
    let no = FromKeeper::Account { ok: false, why: REASON_SIGN_IN_NEEDED };
    let ok = FromKeeper::Account { ok: true, why: REASON_OK };
    let resume = |sub: &str| ToKeeper::AccountResume { sub: sub.into() };

    async fn connect(server: &KeeperServer, sk: &SigningKey) -> TestClient {
        let mut c = TestClient::connect(sk, server.endpoint_addr()).await.unwrap();
        c.send(&ToKeeper::Hello { v: PROTOCOL_VERSION, caps: vec![] }).await.unwrap();
        assert!(matches!(c.recv().await.unwrap(), FromKeeper::Hello { .. }));
        c
    }

    let (a, b) = (signing_key(180), signing_key(181));
    let mut c = connect(&server, &a).await;
    c.send(&resume("sub-alice")).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), no, "never showed a token");
    c.send(&ToKeeper::Account { token: make_id_token(&a, "sub-alice") }).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), ok);
    drop(c);

    let mut c = connect(&server, &a).await;
    c.send(&ToKeeper::Mine).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::CardAck { .. }), "not signed in yet");
    c.send(&resume("sub-alice")).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), ok);
    c.send(&ToKeeper::Mine).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::Mine { .. }));
    // Naming another account signs the connection out.
    c.send(&resume("sub-carol")).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), no);
    c.send(&ToKeeper::Mine).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), FromKeeper::CardAck { .. }));

    let mut other = connect(&server, &b).await;
    other.send(&resume("sub-alice")).await.unwrap();
    assert_eq!(other.recv().await.unwrap(), no, "another device knows only the id");

    c.send(&resume("")).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), no);
    c.send(&resume("sub-alice")).await.unwrap();
    assert_eq!(c.recv().await.unwrap(), no, "signed out");
}
