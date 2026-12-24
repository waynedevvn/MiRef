//! How do two machines reach each other? Prints every path change with MiRef's real sync node.
//!
//! host: `path_probe <dir> <relay url>` prints a ticket. join: `path_probe <dir> <relay url> <ticket>`.
//! Both run for 70 s and print `LAN`, `DIRECT` or `RELAY` with the time since the peer appeared.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    use ref_sync::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    struct NoBlobs(PathBuf);
    impl BlobStore for NoBlobs {
        fn path(&self, _: &str, hash: &str) -> PathBuf {
            self.0.join(hash)
        }
        fn has(&self, _: &str, _: &str) -> bool {
            false
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(&args[0]);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = SyncConfig {
        key_path: dir.join("key"),
        relay_url: Some(args[1].clone()),
        user: UserInfo { user_id: "probe".into(), name: "probe".into(), color: [1, 2, 3] },
        blobs: std::sync::Arc::new(NoBlobs(dir)),
    };
    let (h, rx) = start_without_beacon(cfg).unwrap();
    let board = "path-probe";
    h.set_board_relay(board, Some(&args[1])).unwrap();
    // Time to reach the relay and learn the public addresses.
    std::thread::sleep(Duration::from_secs(7));
    h.join(board, vec![1], args.get(2).cloned().into_iter().collect());
    println!("{}", h.ticket_for_board(board));
    let end = Instant::now() + Duration::from_secs(70);
    let mut up: Option<Instant> = None;
    while Instant::now() < end {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(SyncEvent::PeerUp { .. }) => {
                up.get_or_insert_with(Instant::now);
            }
            Ok(SyncEvent::PeerPath { path, .. }) => {
                println!("{:?} at {:.1?}", path, up.map(|t| t.elapsed()).unwrap_or_default());
            }
            _ => {}
        }
    }
}
