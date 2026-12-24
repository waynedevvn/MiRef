use ref_core::{Core, Device, Effect, Event, Store, net, sync};
use std::cell::RefCell;
use std::collections::BTreeMap;

#[derive(Default)]
struct MemStore(RefCell<BTreeMap<String, Vec<u8>>>);

impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(name).cloned()
    }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

struct TestDevice;
impl Device for TestDevice {
    fn now_ms(&self) -> u64 { 1_700_000_000_000 }
    fn node_id(&self) -> String { "11".repeat(32) }
    fn sign(&self, _: &[u8]) -> String { "00".repeat(64) }
}

/// Matches `postcard::to_stdvec(&EndpointAddr { id, addrs: [TransportAddr::Relay(url)] })`, hex-encoded.
fn encode_relay_ticket(node_hex: &str, relay_url: &str) -> String {
    let mut bytes: Vec<u8> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&node_hex[i..i + 2], 16).unwrap())
        .collect();
    bytes.push(1); // BTreeSet len = 1
    bytes.push(0); // TransportAddr::Relay variant = 0
    let mut len = relay_url.len();
    loop {
        let mut b = (len & 0x7f) as u8;
        len >>= 7;
        if len != 0 {
            b |= 0x80;
        }
        bytes.push(b);
        if len == 0 {
            break;
        }
    }
    bytes.extend_from_slice(relay_url.as_bytes());
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn adopted_relay(effects: &[Effect]) -> Option<String> {
    effects.iter().find_map(|e| match e {
        Effect::Net(net::Out::Start { relay_url, .. }) => relay_url.clone(),
        _ => None,
    })
}

fn open_with_relay(board: &str, relay: &str) -> Vec<Effect> {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_device(Box::new(TestDevice));
    core.dispatch(Event::Set("syncConnection".into(), ref_core::settings::Value::Text("lan".into())), &Default::default());
    let owner = "22".repeat(32);
    let ticket = encode_relay_ticket(&owner, relay);
    let link = sync::make_grant_link(board, &ticket, "lnk1", "sec1");
    core.dispatch(Event::OpenLink(link), &Default::default())
}

#[cfg(not(debug_assertions))]
#[test]
fn release_build_cannot_enable_dev_links() {
    assert!(!sync::dev_links(), "dev_links must be false by default in release builds");
    sync::set_dev_links(true);
    assert!(!sync::dev_links(), "set_dev_links(true) must be a no-op in release builds");
    assert!(
        sync::parse_board_link("http://localhost:5173/b/board-1#t=abc&l=l1&s=s1").is_err(),
        "release builds must reject localhost board links"
    );
    let fx = open_with_relay("board-rel", "http://127.0.0.1:3340/");
    assert_eq!(adopted_relay(&fx), None, "release builds must never adopt http:// ticket relays");
    let https_fx = open_with_relay("board-rel-https", "https://relay.miref.e18.us:8443/");
    assert_eq!(adopted_relay(&https_fx).as_deref(), Some("https://relay.miref.e18.us:8443/"));
}

#[cfg(debug_assertions)]
#[test]
fn debug_build_dev_links_defaults_to_feature_and_limits_http_relays_to_loopback() {
    assert_eq!(sync::dev_links(), cfg!(feature = "dev-links"));

    sync::set_dev_links(false);
    assert!(!sync::dev_links());
    assert!(sync::parse_board_link("http://localhost:5173/b/board-1#t=abc&l=l1&s=s1").is_err());
    let fx_off = open_with_relay("board-off", "http://127.0.0.1:3340/");
    assert_eq!(adopted_relay(&fx_off), None);

    sync::set_dev_links(true);
    assert!(sync::dev_links());
    assert_eq!(
        sync::parse_board_link("http://localhost:5173/b/board-1#t=abc&l=l1&s=s1").unwrap().board,
        "board-1"
    );
    assert!(sync::parse_board_link("http://evil.example.com/b/board-1#t=abc&l=l1&s=s1").is_err());
    let fx_loopback = open_with_relay("board-loopback", "http://127.0.0.1:3340/");
    assert_eq!(adopted_relay(&fx_loopback).as_deref(), Some("http://127.0.0.1:3340/"));
    let fx_evil = open_with_relay("board-evil", "http://evil.example.com:3340/");
    assert_eq!(adopted_relay(&fx_evil), None, "non-loopback http:// relay must be rejected even with dev_links");

    sync::set_dev_links(cfg!(feature = "dev-links"));
}
