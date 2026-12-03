//! One identity for this device: the name it announces to peers and stores with comments, a
//! stable id stored with its comments, and the device-local record of which comments it posted.
//!
//! Presence, cursors and comment authors all read [`author_name`], so a guest is never shown as
//! "Me" to somebody else: "Me" is only how I see my own entries. A guest with neither a display
//! name nor an account announces a nickname made from its node key ("Guest 4F2A"), never the
//! machine's host name, which would tell every board peer what the device is called.
//!
//! Authorship: the `author`/`author_id` of a synced comment are plain data any editor of the board
//! can write, and a change can reach me relayed through another peer, so neither the data nor the
//! sender of a change proves who wrote it. What only I can know is what I posted myself, so
//! [`is_mine`] is decided by a record kept in this device's store ([`remember_mine`]), and the
//! stored id may only veto it (an entry that names someone else is never mine).

use std::collections::BTreeSet;

use crate::i18n::tr;
use crate::settings;
use crate::Core;

/// Whether `name` is one of the interface's words for the reader rather than a real name.
/// `Me` is also the settings default from before guests had names; `You` was the old fallback.
pub fn is_self_alias(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("me") || trimmed.eq_ignore_ascii_case("you")
}

/// The name chosen in Settings → Profile, when it is a real name.
fn configured(core: &Core) -> Option<String> {
    let Some(settings::Value::Text(name)) = core.settings.get("displayName") else { return None };
    let trimmed = name.trim();
    (!trimmed.is_empty() && !is_self_alias(trimmed)).then(|| trimmed.to_owned())
}

/// The signed-in Google or guest account name.
fn signed_in(core: &Core) -> Option<String> {
    let user = core.auth.user.as_ref()?;
    let trimmed = user.name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// A stable nickname for a guest with no name: "Guest" and the first four characters of this
/// device's node key, so two guests on one board tell apart and the same guest reads the same in
/// presence and on comments. Plain "Guest" when the device has no node key.
fn guest_nickname(core: &Core) -> String {
    let guest = tr("Guest").into_owned();
    let tag: String = core.device.node_id().chars().filter(char::is_ascii_alphanumeric).take(4).collect();
    if tag.is_empty() { guest } else { format!("{guest} {}", tag.to_ascii_uppercase()) }
}

/// The name other people see on my cursor, in the presence list and on my comments: the settings
/// display name, else the signed-in account name, else a guest nickname from my node key.
pub fn author_name(core: &Core) -> String {
    configured(core).or_else(|| signed_in(core)).unwrap_or_else(|| guest_nickname(core))
}

/// Stable id stored with my comments: the signed-in account (the same person on every device), or
/// this device's node key for a guest without an account.
pub fn author_id(core: &Core) -> String {
    if let Some(user) = &core.auth.user {
        let sub = user.sub.trim();
        if !sub.is_empty() {
            return format!("google:{sub}");
        }
    }
    let node = core.device.node_id();
    let node = node.trim();
    if !node.is_empty() {
        return format!("node:{node}");
    }
    "device:guest".to_owned()
}

/// The comments this device posted on one board (keys from the comments panel), read from the
/// store the first time that board is asked about.
#[derive(Default)]
pub(crate) struct MyComments {
    board: Option<String>,
    keys: BTreeSet<String>,
}

fn board_key(core: &Core) -> String {
    let id = core.board_id.as_deref().unwrap_or("unsaved");
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn mine_path(board: &str) -> String {
    format!("comments/{board}.mine.json")
}

fn with_mine<R>(core: &Core, f: impl FnOnce(&mut BTreeSet<String>) -> R) -> R {
    let board = board_key(core);
    let mut cache = core.my_comments.borrow_mut();
    if cache.board.as_deref() != Some(board.as_str()) {
        cache.keys = core
            .store
            .read(&mine_path(&board))
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        cache.board = Some(board);
    }
    f(&mut cache.keys)
}

/// Record that I just posted the comment `key` on the open board. Only this device's own posting
/// path calls it; nothing that arrives over sync can.
pub(crate) fn remember_mine(core: &Core, key: &str) {
    let board = board_key(core);
    let bytes = with_mine(core, |keys| {
        keys.insert(key.to_owned());
        serde_json::to_vec(keys).unwrap_or_default()
    });
    let _ = core.store.write(&mine_path(&board), &bytes);
}

/// Whether comment `key` on the open board is mine under `expected_id`.
pub(crate) fn is_mine_as(core: &Core, key: &str, author_id: &str, expected_id: &str) -> bool {
    let id = author_id.trim();
    if !id.is_empty() && id != expected_id {
        return false;
    }
    with_mine(core, |keys| keys.contains(key))
}

/// Whether comment `key` on the open board is mine: I posted it from this device and its stored
/// author id, when it has one, is still mine. A peer writing my id into its own comment does not
/// make it mine, and an older build that drops `author_id` on rewrite does not take mine away.
pub fn is_mine(core: &Core, key: &str, author_id: &str) -> bool {
    is_mine_as(core, key, author_id, &self::author_id(core))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    struct TestDevice {
        now: u64,
        offset: i64,
        node: String,
        machine: String,
    }

    impl Device for TestDevice {
        fn now_ms(&self) -> u64 { self.now }
        fn utc_offset_ms(&self) -> i64 { self.offset }
        fn node_id(&self) -> String { self.node.clone() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
        fn machine_name(&self) -> String { self.machine.clone() }
        fn process_id(&self) -> u32 { 1 }
    }

    fn core() -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_device(Box::new(TestDevice {
            now: 1_795_118_400_000,
            offset: 7 * 3_600_000,
            node: "ab".repeat(32),
            machine: "WINX64".into(),
        }));
        core
    }

    #[test]
    fn my_name_is_real_and_aliases_are_never_broadcast() {
        let mut core = core();
        // The settings default is the reader's word "Me", not a name to send to other people.
        assert_eq!(core.settings.get("displayName"), Some(&settings::Value::Text("Me".into())));
        // No name configured: a nickname from the node key, never the host name "WINX64".
        assert_eq!(author_name(&core), "Guest ABAB");

        core.dispatch(
            crate::Event::Set("displayName".into(), settings::Value::Text("Me".into())),
            &Default::default(),
        );
        assert_eq!(author_name(&core), "Guest ABAB");

        core.dispatch(
            crate::Event::Set("displayName".into(), settings::Value::Text("Linh Vo".into())),
            &Default::default(),
        );
        assert_eq!(author_name(&core), "Linh Vo");
        assert_ne!(author_id(&core), author_id(&core_with_user("other-sub")));
    }

    fn core_with_user(sub: &str) -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_device(Box::new(TestDevice {
            now: 0, offset: 0, node: "cd".repeat(32), machine: "studio-mac".into(),
        }));
        core.auth.user = Some(crate::auth::User {
            sub: sub.into(),
            email: "linh@example.com".into(),
            name: "Linh Vo".into(),
            picture: String::new(),
        });
        core
    }

    #[test]
    fn signed_in_name_is_the_fallback_and_its_sub_is_the_author_id() {
        let core = core_with_user("google-sub-1");
        assert_eq!(author_name(&core), "Linh Vo");
        assert_eq!(author_id(&core), "google:google-sub-1");
    }

    #[test]
    fn only_comments_posted_here_are_mine() {
        let core = core_with_user("google-sub-1");
        let me = author_id(&core);
        // Synced data naming me (a peer can write any id) is not mine until I posted it here.
        assert!(!is_mine(&core, "item:c-1", &me));
        remember_mine(&core, "item:c-1");
        assert!(is_mine(&core, "item:c-1", &me));
        // An older build dropped the id on rewrite: still mine. Someone else's id: never mine.
        assert!(is_mine(&core, "item:c-1", ""));
        assert!(!is_mine(&core, "item:c-1", "node:another-device"));
    }
}
