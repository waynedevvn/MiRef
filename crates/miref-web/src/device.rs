//! `ref_core::Device` backed by `Host.now`, a 32-byte Ed25519 node key, and the guest display name.
use crate::host::HostPort;
use ref_core::Device;
use std::cell::RefCell;
use std::rc::Rc;

pub struct WebDevice {
    key: [u8; 32],
    node_id: String,
    host: Rc<dyn HostPort>,
    guest_name: Rc<RefCell<String>>,
}

impl WebDevice {
    pub fn new(key: [u8; 32], host: Rc<dyn HostPort>, guest_name: Rc<RefCell<String>>) -> Self {
        let node_id = ref_sync::node_id_from_key(&key);
        Self { key, node_id, host, guest_name }
    }

    pub fn node_id_str(&self) -> &str {
        &self.node_id
    }
}

impl Device for WebDevice {
    fn now_ms(&self) -> u64 {
        self.host.now_ms()
    }

    fn utc_offset_ms(&self) -> i64 {
        #[cfg(target_arch = "wasm32")]
        {
            let minutes = js_sys::Date::new_0().get_timezone_offset();
            if minutes.is_finite() {
                return -(minutes.round() as i64) * 60_000;
            }
        }
        0
    }

    fn node_id(&self) -> String {
        self.node_id.clone()
    }

    fn sign(&self, bytes: &[u8]) -> String {
        ref_sync::sign_with_key(&self.key, bytes)
    }

    fn machine_name(&self) -> String {
        let name = self.guest_name.borrow();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            "Guest".to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    /// X25519 agreement of this node key with another node key (keep records' sealed board keys).
    fn dh(&self, their_public: &[u8; 32]) -> Option<[u8; 32]> {
        ref_keep::keys::node_dh(&self.key, their_public)
    }
}
