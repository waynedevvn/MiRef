//! Browser sync integration test against a native `host_peer` over `iroh-relay --dev`.
//! Run via `bash crates/ref-sync/tests/web/run.sh`.

#![cfg(target_arch = "wasm32")]

use anyhow::Result;
use n0_future::time::timeout;
use ref_sync::{
    BlobIo, BlobPolicy, BlobSink, BlobSource, BoxFuture, LiveFrame, SinkOutcome, SyncEvent, UserInfo, WebConfig, peer_node_id,
    start_web,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

#[derive(Default)]
struct MemBlobIo {
    blobs: Arc<Mutex<HashMap<(String, String), Vec<u8>>>>,
}

impl MemBlobIo {
    fn get(&self, board: &str, hash: &str) -> Option<Vec<u8>> {
        self.blobs.lock().unwrap().get(&(board.to_owned(), hash.to_owned())).cloned()
    }
}

struct MemBlobSink {
    blobs: Arc<Mutex<HashMap<(String, String), Vec<u8>>>>,
    board: String,
    hash: String,
    buf: Vec<u8>,
}

impl BlobSink for MemBlobSink {
    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> BoxFuture<'a, Result<()>> {
        self.buf.extend_from_slice(chunk);
        Box::pin(async { Ok(()) })
    }

    fn finish(self: Box<Self>, outcome: SinkOutcome) -> BoxFuture<'static, Result<()>> {
        if outcome == SinkOutcome::Complete {
            self.blobs.lock().unwrap().insert((self.board, self.hash), self.buf);
        }
        Box::pin(async { Ok(()) })
    }
}

/// Serves from memory but yields to the event loop on open and on every read, like
/// the IndexedDB-backed `WebBlobIo`.
struct MemBlobSource {
    data: Vec<u8>,
    offset: usize,
    pos: usize,
}

impl BlobSource for MemBlobSource {
    fn total(&self) -> u64 {
        self.data.len() as u64
    }
    fn offset(&self) -> u64 {
        self.offset as u64
    }
    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async move {
            n0_future::time::sleep(Duration::from_millis(1)).await;
            let n = buf.len().min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        })
    }
}

/// The blob this browser serves (same bytes as `up_blob` in `examples/host_peer.rs`).
fn up_blob() -> Vec<u8> {
    (0..3 * 1024 * 1024u32).map(|i| ((i.wrapping_mul(17).wrapping_add(5)) % 251) as u8).collect()
}

impl BlobIo for MemBlobIo {
    fn has(&self, board: &str, hash: &str) -> bool {
        self.blobs.lock().unwrap().contains_key(&(board.to_owned(), hash.to_owned()))
    }

    fn open_sink(&self, board: &str, hash: &str, _offset: u64, total: u64) -> BoxFuture<'static, Result<Box<dyn BlobSink>>> {
        let sink = MemBlobSink {
            blobs: self.blobs.clone(),
            board: board.to_owned(),
            hash: hash.to_owned(),
            buf: Vec::with_capacity(total as usize),
        };
        Box::pin(async move { Ok(Box::new(sink) as Box<dyn BlobSink>) })
    }

    fn open_source(&self, board: &str, hash: &str, offset: u64) -> BoxFuture<'static, Result<Option<Box<dyn BlobSource>>>> {
        let data = self.get(board, hash);
        Box::pin(async move {
            n0_future::time::sleep(Duration::from_millis(5)).await;
            Ok(data.map(|data| {
                let offset = if offset as usize <= data.len() { offset as usize } else { 0 };
                Box::new(MemBlobSource { data, offset, pos: offset }) as Box<dyn BlobSource>
            }))
        })
    }
}

#[wasm_bindgen_test]
async fn web_peer_exchanges_hello_join_doc_blob_and_datagram() {
    let relay = option_env!("MIREF_WEB_TEST_RELAY")
        .expect("MIREF_WEB_TEST_RELAY not set; run via `bash crates/ref-sync/tests/web/run.sh`");
    let ticket = option_env!("MIREF_WEB_TEST_TICKET")
        .expect("MIREF_WEB_TEST_TICKET not set; run via `bash crates/ref-sync/tests/web/run.sh`");
    let board = option_env!("MIREF_WEB_TEST_BOARD").unwrap_or("web-sync-test");
    let expected_doc_hash = option_env!("MIREF_WEB_TEST_DOC_HASH")
        .expect("MIREF_WEB_TEST_DOC_HASH not set; run via `bash crates/ref-sync/tests/web/run.sh`");
    let expected_blob_hash = option_env!("MIREF_WEB_TEST_BLOB_HASH")
        .expect("MIREF_WEB_TEST_BLOB_HASH not set; run via `bash crates/ref-sync/tests/web/run.sh`");
    let up_hash = option_env!("MIREF_WEB_TEST_UP_HASH")
        .expect("MIREF_WEB_TEST_UP_HASH not set; run via `bash crates/ref-sync/tests/web/run.sh`");
    let up = up_blob();
    assert_eq!(blake3::hash(&up).to_hex().as_str(), up_hash, "host_peer and this test disagree on the upload blob");
    let host_node = peer_node_id(ticket).expect("ticket names the host");

    let store = Arc::new(MemBlobIo::default());
    store.blobs.lock().unwrap().insert((board.to_owned(), up_hash.to_owned()), up);
    let (handle, mut rx) = start_web(WebConfig {
        key: [9u8; 32],
        relay_url: relay.to_owned(),
        user: UserInfo { user_id: "web-guest".into(), name: "WebTest".into(), color: [200, 80, 40] },
        blobs: store.clone(),
        policy: BlobPolicy::Visible,
        // Starts as a viewer; turned into a server below, as when the access record says "editor".
        serve: false,
    })
    .await
    .expect("start_web");

    handle.join(board, b"web-v1".to_vec(), vec![ticket.to_owned()]);
    handle.want_blobs(board, vec![expected_blob_hash.to_owned()]);
    handle.prioritize_blobs(board, vec![expected_blob_hash.to_owned()]);
    // Remembered while serving is off, announced by `set_serve(true)`.
    handle.have_blobs(board, vec![up_hash.to_owned()]);
    handle.set_serve(true);

    let mut got_peer_up = false;
    let mut got_doc_hello = false;
    let mut got_doc = false;
    let mut got_blob_progress = false;
    let mut got_blob_ready = false;
    let mut got_datagram = false;
    let mut served = 0;
    let mut host_verified = false;

    let run = async {
        while !(got_peer_up && got_doc_hello && got_doc && got_blob_ready && got_datagram && served > 0 && host_verified) {
            let Some(ev) = rx.recv().await else {
                panic!("sync event stream ended early");
            };
            match ev {
                SyncEvent::PeerUp { board: b, user, .. } if b == board => {
                    assert_eq!(user.name, "HostPeer");
                    got_peer_up = true;
                }
                SyncEvent::DocHello { board: b, version, .. } if b == board => {
                    assert_eq!(version, b"host-v1");
                    got_doc_hello = true;
                }
                SyncEvent::DocUpdate { board: b, bytes, .. } if b == board && bytes.starts_with(b"blob-ok:") => {
                    assert_eq!(&bytes[8..], up_hash.as_bytes(), "blake3 of the uploaded blob on the native side");
                    host_verified = true;
                }
                SyncEvent::BlobServed { board: b, hash, node } if b == board => {
                    assert_eq!((hash.as_str(), node.as_str()), (up_hash, host_node.as_str()));
                    served += 1;
                }
                SyncEvent::DocUpdate { board: b, bytes, .. } if b == board => {
                    assert_eq!(bytes.len(), 1024 * 1024, "expected 1 MiB doc frame");
                    assert_eq!(blake3::hash(&bytes).to_hex().as_str(), expected_doc_hash);
                    got_doc = true;
                }
                SyncEvent::BlobProgress { board: b, hash, total, .. } if b == board && hash == expected_blob_hash => {
                    assert_eq!(total, 3 * 1024 * 1024);
                    got_blob_progress = true;
                }
                SyncEvent::BlobReady { board: b, hash } if b == board && hash == expected_blob_hash => {
                    let data = store.get(board, &hash).expect("blob written to sink");
                    assert_eq!(data.len(), 3 * 1024 * 1024, "expected 3 MiB blob");
                    assert_eq!(blake3::hash(&data).to_hex().as_str(), expected_blob_hash);
                    got_blob_ready = true;
                }
                SyncEvent::LiveFrame { board: b, bytes, .. } if b == board => {
                    let parsed = LiveFrame::parse(&bytes).expect("valid LiveFrame datagram");
                    assert_eq!(parsed.kind, 1);
                    got_datagram = true;
                }
                SyncEvent::Error(e) => panic!("unexpected sync error: {e}"),
                _ => {}
            }
        }
    };

    timeout(Duration::from_secs(45), run).await.unwrap_or_else(|_| {
        panic!(
            "timed out waiting for web sync checks: peer_up={got_peer_up} doc_hello={got_doc_hello} doc={got_doc} blob={got_blob_ready} datagram={got_datagram} served={served} host_verified={host_verified}"
        )
    });
    assert!(got_blob_progress, "expected at least one BlobProgress event");
    assert_eq!(served, 1, "BlobServed once for the one upload");

    handle.shutdown();
}
