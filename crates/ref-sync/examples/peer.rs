//! Cross-machine sync probe: one `host` and one `join` node exchange a board doc both ways
//! and a blob, over the same transport the app uses.
//!
//! host: `peer host <dir> <doc-file> <blob-file>` writes `<dir>/ticket.txt`, then serves until done.
//! join: `peer join <dir> <ticket> <blob-hash>` prints `OK doc=<hash> blob=<hash>` when everything arrived.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    native::run();
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
use ref_sync::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BOARD: &str = "probe-board";

struct Store(PathBuf);

impl BlobStore for Store {
    fn path(&self, board: &str, hash: &str) -> PathBuf {
        self.0.join(board).join(hash)
    }
    fn has(&self, board: &str, hash: &str) -> bool {
        self.path(board, hash).is_file()
    }
}

fn cfg(dir: &Path, name: &str) -> SyncConfig {
    fs::create_dir_all(dir).unwrap();
    SyncConfig {
        key_path: dir.join("key"),
        relay_url: None,
        user: UserInfo { user_id: name.into(), name: name.into(), color: [1, 2, 3] },
        blobs: Arc::new(Store(dir.join("blobs"))),
    }
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(&args[1]);
    let os = std::env::consts::OS;
    match args[0].as_str() {
        "host" => {
            let doc = fs::read(&args[2]).unwrap();
            let blob = fs::read(&args[3]).unwrap();
            let c = cfg(&dir, os);
            let bh = hash(&blob);
            let p = c.blobs.path(BOARD, &bh);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, &blob).unwrap();
            let (h, rx) = start(c).unwrap();
            h.join(BOARD, vec![9], vec![]);
            h.have_blobs(BOARD, vec![bh.clone()]);
            fs::write(dir.join("ticket.txt"), h.ticket()).unwrap();
            println!("host {os} node={} doc={} blob={bh}", h.node_id(), hash(&doc));
            let end = Instant::now() + Duration::from_secs(180);
            while Instant::now() < end {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(SyncEvent::PeerUp { user, .. }) => println!("peer up: {}", user.name),
                    Ok(SyncEvent::DocHello { node, .. }) => h.send_doc_to(BOARD, &node, doc.clone()),
                    Ok(SyncEvent::DocUpdate { bytes, .. }) => {
                        println!("got doc from peer: {}", String::from_utf8_lossy(&bytes));
                        fs::write(dir.join("done"), b"").unwrap();
                    }
                    Ok(SyncEvent::Error(e)) => println!("error: {e}"),
                    _ => {}
                }
                if dir.join("done").exists() {
                    break;
                }
            }
            // Keep serving the blob after the peer's doc arrived.
            std::thread::sleep(Duration::from_secs(30));
        }
        "join" => {
            let c = cfg(&dir, os);
            let blobs = c.blobs.clone();
            let (h, rx) = start(c).unwrap();
            h.join(BOARD, vec![1], vec![args[2].clone()]);
            let end = Instant::now() + Duration::from_secs(120);
            let (mut doc, mut want) = (None::<String>, None::<String>);
            while Instant::now() < end {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(SyncEvent::PeerUp { node, user, .. }) => {
                        println!("peer up: {}", user.name);
                        h.send_doc_to(BOARD, &node, format!("hello from {os}").into_bytes());
                        h.want_blobs(BOARD, vec![args[3].clone()]);
                    }
                    Ok(SyncEvent::DocUpdate { bytes, .. }) => {
                        doc = Some(hash(&bytes));
                        println!("doc {} bytes", bytes.len());
                    }
                    Ok(SyncEvent::BlobReady { hash: hh, .. }) => {
                        let got = hash(&fs::read(blobs.path(BOARD, &hh)).unwrap());
                        want = Some(got);
                    }
                    Ok(SyncEvent::Error(e)) => println!("error: {e}"),
                    _ => {}
                }
                if let (Some(d), Some(b)) = (&doc, &want) {
                    println!("OK doc={d} blob={b}");
                    return;
                }
            }
            println!("TIMEOUT doc={doc:?} blob={want:?}");
            std::process::exit(1);
        }
        _ => panic!("usage: peer host|join ..."),
    }
}
}
