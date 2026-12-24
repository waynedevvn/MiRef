//! `Effect::Net` → `SyncHandle` and `SyncEvent` → `Event::Net`, as `spikes/gpui-native/src/services.rs` does.
use ref_core::net;
use ref_sync::{SyncEvent, SyncHandle, UserInfo};

const DEFAULT_COLOR: [u8; 3] = [36, 88, 211];

pub fn apply_net_out(handle: &SyncHandle, user: &UserInfo, out: net::Out) {
    match out {
        net::Out::Start { .. } => {}
        net::Out::UpdateUser { user } => handle.update_user(to_user_info(&user)),
        net::Out::Join { board, version, peers } => handle.join(&board, version, peers),
        net::Out::Leave { board } => handle.leave(&board),
        net::Out::Allow { board, nodes } => handle.set_allowed(&board, nodes),
        net::Out::Doc { board, to: Some(node), bytes } => handle.send_doc_to(&board, &node, bytes),
        net::Out::Doc { board, to: None, bytes } => handle.send_doc(&board, bytes),
        net::Out::Access { board, node, bytes } => handle.send_access(&board, &node, bytes),
        net::Out::Presence { board, presence } => handle.send_presence(
            &board,
            ref_sync::Presence {
                user: user.clone(),
                cursor: presence.cursor,
                drag_rect: presence.drag_rect,
                selection: presence.selection,
                viewport: presence.viewport,
                live: presence.live,
            },
        ),
        net::Out::HaveBlobs { board, hashes } => handle.have_blobs(&board, hashes),
        net::Out::WantBlobs { board, hashes } => handle.want_blobs(&board, hashes),
        net::Out::PrioritizeBlobs { board, hashes } => handle.prioritize_blobs(&board, hashes),
        net::Out::Keeper { addr } => handle.keeper_set(addr),
        net::Out::KeepOpen { board, keep, proof, after } => handle.keeper_open(&board, keep, proof, after),
        net::Out::KeepClose { board } => handle.keeper_close(&board),
        net::Out::KeepSend { board, frame } => handle.keeper_send(&board, frame),
        net::Out::KeepAccount { addr } => handle.keeper_account(addr),
        net::Out::KeepAccountSend { frame } => handle.keeper_account_send(frame),
        net::Out::KeepBlobs { board, blobs } => handle.keeper_blobs(&board, blobs.into_iter().map(to_sync_blob).collect()),
        net::Out::KeepRecord { board, bytes } => handle.send_keep(&board, bytes),
        net::Out::CommentsJoin { board, version } => handle.join_comments(&board, version),
        net::Out::CommentsDoc { board, to: Some(node), bytes } => handle.send_comments_to(&board, &node, bytes),
        net::Out::CommentsDoc { board, to: None, bytes } => handle.send_comments(&board, bytes),
    }
}

pub fn map_sync_event(event: SyncEvent) -> Option<net::In> {
    Some(match event {
        SyncEvent::PeerUp { board, node, user } => net::In::PeerUp { board, node, user: to_peer_user(user) },
        SyncEvent::PeerDown { board, node } => net::In::PeerDown { board, node },
        SyncEvent::PeerSeen { board, node } => net::In::PeerSeen { board, node },
        SyncEvent::DocHello { board, node, version } => net::In::DocHello { board, node, version },
        SyncEvent::DocUpdate { board, node, bytes } => net::In::DocUpdate { board, node, bytes },
        SyncEvent::Presence { board, node, presence } => net::In::Presence {
            board,
            node,
            presence: net::Presence {
                cursor: presence.cursor,
                drag_rect: presence.drag_rect,
                selection: presence.selection,
                viewport: presence.viewport,
                live: presence.live,
            },
        },
        SyncEvent::Access { board, node, bytes } => net::In::Access { board, node, bytes },
        SyncEvent::BlobReady { board, hash } => net::In::BlobReady { board, hash },
        SyncEvent::BlobProgress { board, hash, done, total } => net::In::BlobProgress { board, hash, done, total },
        SyncEvent::BlobServed { board, hash, node } => net::In::BlobServed { board, hash, node },
        SyncEvent::Error(msg) => net::In::Error(msg),
        SyncEvent::KeeperUp { board } => net::In::KeeperUp { board },
        SyncEvent::KeeperDown { board } => net::In::KeeperDown { board },
        SyncEvent::KeeperFrame { board, bytes } => net::In::KeeperFrame { board, bytes },
        SyncEvent::KeeperAccountUp => net::In::KeeperAccountUp,
        SyncEvent::KeeperAccountFrame { bytes } => net::In::KeeperAccountFrame { bytes },
        SyncEvent::KeepRecord { board, node, bytes } => net::In::KeepRecord { board, node, bytes },
        SyncEvent::KeptBlob { board, hash, ok, ct_hash } => net::In::KeptBlob { board, hash, ok, ct_hash },
        SyncEvent::PeerCaps { board, node, share2 } => net::In::PeerCaps { board, node, share2 },
        SyncEvent::PeerPath { board, node, path } => net::In::PeerPath {
            board,
            node,
            path: match path {
                ref_sync::PeerPath::Lan => net::PeerPath::Lan,
                ref_sync::PeerPath::Direct => net::PeerPath::Direct,
                ref_sync::PeerPath::WebRtc => net::PeerPath::WebRtc,
                ref_sync::PeerPath::Relay => net::PeerPath::Relay,
            },
        },
        SyncEvent::CommentsHello { board, node, version } => net::In::CommentsHello { board, node, version },
        SyncEvent::CommentsUpdate { board, node, bytes } => net::In::CommentsUpdate { board, node, bytes },
        SyncEvent::LiveFrame { .. } => return None,
    })
}

fn to_sync_blob(blob: net::KeptBlob) -> ref_sync::KeptBlob {
    ref_sync::KeptBlob { hash: blob.hash, id: blob.id, key: blob.key, upload: blob.upload }
}

pub fn to_user_info(user: &net::PeerUser) -> UserInfo {
    let user_id = if !user.email.trim().is_empty() {
        user.email.trim().to_owned()
    } else if !user.name.trim().is_empty() {
        user.name.trim().to_owned()
    } else {
        "local-user".to_owned()
    };
    UserInfo { user_id, name: user.name.clone(), color: parse_hex_rgb(&user.color).unwrap_or(DEFAULT_COLOR) }
}

pub fn to_peer_user(user: UserInfo) -> net::PeerUser {
    let email = if user.user_id.contains('@') { user.user_id.to_lowercase() } else { String::new() };
    net::PeerUser {
        name: user.name,
        email,
        color: format!("#{:02x}{:02x}{:02x}", user.color[0], user.color[1], user.color[2]),
        picture: String::new(),
    }
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let raw = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if raw.len() != 6 || !raw.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some([r, g, b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeper_events_map_one_to_one() {
        let b = || "board".to_owned();
        assert!(matches!(map_sync_event(SyncEvent::KeeperUp { board: b() }), Some(net::In::KeeperUp { board }) if board == "board"));
        assert!(matches!(map_sync_event(SyncEvent::KeeperAccountUp), Some(net::In::KeeperAccountUp)));
        assert!(matches!(
            map_sync_event(SyncEvent::KeeperAccountFrame { bytes: vec![4, 5] }),
            Some(net::In::KeeperAccountFrame { bytes }) if bytes == [4, 5]
        ));
        assert!(matches!(map_sync_event(SyncEvent::KeeperDown { board: b() }), Some(net::In::KeeperDown { .. })));
        assert!(matches!(
            map_sync_event(SyncEvent::KeeperFrame { board: b(), bytes: vec![1, 2] }),
            Some(net::In::KeeperFrame { bytes, .. }) if bytes == [1, 2]
        ));
        assert!(matches!(
            map_sync_event(SyncEvent::KeepRecord { board: b(), node: "n".into(), bytes: vec![3] }),
            Some(net::In::KeepRecord { node, bytes, .. }) if node == "n" && bytes == [3]
        ));
        assert!(matches!(
            map_sync_event(SyncEvent::KeptBlob { board: b(), hash: "h".into(), ok: true, ct_hash: [7; 32] }),
            Some(net::In::KeptBlob { hash, ok: true, ct_hash, .. }) if hash == "h" && ct_hash == [7; 32]
        ));
    }

    #[test]
    fn kept_blob_fields_carry_over() {
        let blob = to_sync_blob(net::KeptBlob { hash: "h".into(), id: [1; 16], key: [2; 32], upload: true });
        assert_eq!(blob, ref_sync::KeptBlob { hash: "h".into(), id: [1; 16], key: [2; 32], upload: true });
    }
}
