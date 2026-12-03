use ed25519_dalek::{Signer, SigningKey};
use ref_core::action::Action;
use ref_core::arrange;
use ref_core::auth;
use ref_core::doc::Board;
use ref_core::drop::{DropFile, DropItem, DropPayload};
use ref_core::tool::{Tool, place};
use ref_core::ui::Panel;
use ref_core::{Capabilities, Core, Device, Effect, Event, MediaLimits, Store, access, dedup, library, media, net, sync};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Default)]
struct MemStore {
    files: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
    writes: Rc<RefCell<BTreeMap<String, usize>>>,
    panic_on_blob_read: bool,
}

impl MemStore {
    fn write_count(&self, name: &str) -> usize {
        self.writes.borrow().get(name).copied().unwrap_or(0)
    }
}

impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        if self.panic_on_blob_read && (name.contains("/blobs/") || name.starts_with("blobs/")) {
            panic!("unexpected synchronous blob read while media_bytes is off: {name}");
        }
        self.files.borrow().get(name).cloned()
    }

    fn size(&self, name: &str) -> Option<u64> {
        // The browser store answers sizes from its host's blob index, never by pulling the bytes up.
        self.files.borrow().get(name).map(|bytes| bytes.len() as u64)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.files.borrow_mut().insert(name.into(), bytes.into());
        *self.writes.borrow_mut().entry(name.into()).or_insert(0) += 1;
        Ok(())
    }

    fn remove(&self, name: &str) -> std::io::Result<()> {
        let prefix = format!("{name}/");
        self.files
            .borrow_mut()
            .retain(|k, _| k != name && !k.starts_with(&prefix));
        Ok(())
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        let mut names = std::collections::BTreeSet::new();
        for key in self.files.borrow().keys() {
            if let Some(rest) = key.strip_prefix(&prefix)
                && let Some(head) = rest.split('/').next()
                && !head.is_empty()
            {
                names.insert(head.to_owned());
            }
        }
        names.into_iter().collect()
    }
}

#[derive(Clone)]
struct FakeDevice {
    key: SigningKey,
    now: Rc<RefCell<u64>>,
    name: String,
}

impl FakeDevice {
    fn new(seed: u8, name: &str) -> Self {
        Self {
            key: SigningKey::from_bytes(&[seed; 32]),
            now: Rc::new(RefCell::new(1_700_000_000_000)),
            name: name.into(),
        }
    }
}

impl Device for FakeDevice {
    fn node_id(&self) -> String {
        self.key
            .verifying_key()
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn sign(&self, bytes: &[u8]) -> String {
        self.key
            .sign(bytes)
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn now_ms(&self) -> u64 {
        *self.now.borrow()
    }

    fn machine_name(&self) -> String {
        self.name.clone()
    }
}

fn make_core(store: MemStore, device: FakeDevice, seed: u64, caps: Capabilities) -> Core {
    let mut core = Core::new(Box::new(store), seed);
    core.set_device(Box::new(device));
    core.set_capabilities(caps);
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    core
}

fn setup_owner_and_guest(
    role: access::Role,
    guest_caps: Capabilities,
) -> (Core, MemStore, FakeDevice, Core, MemStore, FakeDevice, String, String) {
    let owner_store = MemStore::default();
    let owner_dev = FakeDevice::new(11, "OwnerMac");
    let owner_node = owner_dev.node_id();
    let mut owner = make_core(owner_store.clone(), owner_dev.clone(), 1, Capabilities::all());
    owner.dispatch(
        Event::Auth(auth::In::Status {
            user: Some(auth::User {
                sub: "owner-sub".into(),
                name: "Owner".into(),
                email: "owner@example.com".into(),
                picture: String::new(),
            }),
            client_id: "test-client-id".into(),
        }),
        &Default::default(),
    );

    let mut rect = place(Tool::Rectangle, [200., 200.], 1.0, 0).unwrap();
    rect.id = "r1".into();
    rect.name = "Original".into();
    let _ = library::create_fixture(&mut owner, "Shared Board", vec![rect]);
    let board_id = owner.board_id().unwrap().to_owned();

    // Seed an authentic rev-1 owner access record signed by owner_dev.
    let body = access::AccessBody {
        board: board_id.clone(),
        owner_node: owner_node.clone(),
        rev: 1,
        members: vec![access::Member {
            email: "owner@example.com".into(),
            name: "Owner".into(),
            role: access::Role::Owner,
            nodes: vec![owner_node.clone()],
            picture: String::new(),
            expires_ms: None,
            sub: String::new(),
        }],
        signer: owner_node.clone(),
        ..Default::default()
    };
    let mut sign_msg = b"miref-board-access-v1\0".to_vec();
    sign_msg.extend(serde_json::to_vec(&body).unwrap());
    let signed = access::SignedAccess {
        body,
        signature: owner_dev.sign(&sign_msg),
    };
    owner_store
        .write(&format!("access/{board_id}.json"), &serde_json::to_vec(&signed).unwrap())
        .unwrap();
    owner_store
        .write(&format!("access/{board_id}.log.json"), &serde_json::to_vec(&vec![signed]).unwrap())
        .unwrap();

    let host_fx = sync::host(&mut owner, &board_id);
    assert!(!host_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{host_fx:?}");
    let _ = sync::on_net(
        &mut owner,
        net::In::Started {
            board: board_id.clone(),
            node: owner_node.clone(),
            ticket: owner_node.clone(),
        },
    );

    let link_fx = access::create_link(&mut owner, &board_id, role, false).unwrap();
    let link_url = link_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Copy(u) => Some(u),
            _ => None,
        })
        .expect("guest link copied");

    let guest_store = MemStore::default();
    let guest_dev = FakeDevice::new(22, "GuestBrowser");
    let guest_node = guest_dev.node_id();
    let mut guest = make_core(guest_store.clone(), guest_dev.clone(), 2, guest_caps);

    let _ = sync::open_link(&mut guest, &link_url);
    let _ = sync::on_net(
        &mut guest,
        net::In::Started {
            board: board_id.clone(),
            node: guest_node.clone(),
            ticket: guest_node.clone(),
        },
    );
    let seen_fx = sync::on_net(
        &mut guest,
        net::In::PeerSeen {
            board: board_id.clone(),
            node: owner_node.clone(),
        },
    );
    let join_bytes = seen_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("guest sends LinkJoin");

    let admit_fx = sync::on_net(
        &mut owner,
        net::In::Access {
            board: board_id.clone(),
            node: guest_node.clone(),
            bytes: join_bytes,
        },
    );
    let rec_bytes = admit_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner sends access record");

    let _ = sync::on_net(
        &mut guest,
        net::In::Access {
            board: board_id.clone(),
            node: owner_node.clone(),
            bytes: rec_bytes,
        },
    );
    let _ = sync::on_net(
        &mut owner,
        net::In::PeerUp {
            board: board_id.clone(),
            node: guest_node.clone(),
            user: net::PeerUser::default(),
        },
    );
    let _ = sync::on_net(
        &mut guest,
        net::In::PeerUp {
            board: board_id.clone(),
            node: owner_node.clone(),
            user: net::PeerUser::default(),
        },
    );

    // Exchange initial snapshot via DocHello -> DocUpdate.
    let hello_fx = sync::on_net(
        &mut owner,
        net::In::DocHello {
            board: board_id.clone(),
            node: guest_node.clone(),
            version: Vec::new(),
        },
    );
    let doc_bytes = hello_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { to: Some(n), bytes, .. }) if n == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner answers DocHello");
    let _ = sync::on_net(
        &mut guest,
        net::In::DocUpdate {
            board: board_id.clone(),
            node: owner_node,
            bytes: doc_bytes,
        },
    );

    (owner, owner_store, owner_dev, guest, guest_store, guest_dev, board_id, link_url)
}

fn patterned_png(w: u32, h: u32, variant: u8) -> Vec<u8> {
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / w.max(1) as f32;
            let fy = y as f32 / h.max(1) as f32;
            let luma = match variant {
                0 => ((1.0 - fx) * 180.0 + (1.0 - fy) * 50.0).clamp(0.0, 255.0) as u8,
                1 => (fx * 200.0 + fy * 30.0).clamp(0.0, 255.0) as u8,
                _ => {
                    if (fx - 0.5).abs() + (fy - 0.5).abs() < 0.35 { 240 } else { 20 }
                }
            };
            img.put_pixel(x, y, image::Rgba([luma, luma, luma, 255]));
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn ftyp_box(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
    let size = (16 + compat.len() * 4) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(major);
    out.extend_from_slice(&0u32.to_be_bytes());
    for c in compat {
        out.extend_from_slice(*c);
    }
    out
}

/// Build a valid baseline JPEG of `w x h` with an EXIF APP1 orientation tag (`1..=8`).
fn jpeg_with_exif_orientation(w: u32, h: u32, orientation: u16) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([120, 160, 200]));
    let mut raw = std::io::Cursor::new(Vec::new());
    img.write_to(&mut raw, image::ImageFormat::Jpeg).unwrap();
    let jpeg = raw.into_inner();
    assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);

    // Build minimal little-endian TIFF EXIF APP1 payload with 1 IFD0 entry (tag 0x0112 Orientation).
    let mut exif = Vec::new();
    exif.extend_from_slice(b"Exif\0\0");
    exif.extend_from_slice(b"II"); // little-endian
    exif.extend_from_slice(&42u16.to_le_bytes());
    exif.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
    exif.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
    exif.extend_from_slice(&0x0112u16.to_le_bytes()); // Tag: Orientation
    exif.extend_from_slice(&3u16.to_le_bytes()); // Type: SHORT
    exif.extend_from_slice(&1u32.to_le_bytes()); // Count: 1
    exif.extend_from_slice(&orientation.to_le_bytes()); // Value
    exif.extend_from_slice(&0u16.to_le_bytes()); // Padding
    exif.extend_from_slice(&0u32.to_le_bytes()); // Next IFD offset = 0

    let app1_len = (exif.len() + 2) as u16;
    let mut out = Vec::with_capacity(jpeg.len() + exif.len() + 4);
    out.extend_from_slice(&jpeg[0..2]); // SOI
    out.extend_from_slice(&[0xFF, 0xE1]); // APP1 marker
    out.extend_from_slice(&app1_len.to_be_bytes());
    out.extend_from_slice(&exif);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn flush_saves_snapshot_and_emits_doc_only_for_editors() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    assert!(!guest.unsent_changes());
    assert_eq!(sync::status_note(&guest), None);

    let snap_before = guest_store
        .read(&format!("boards/{board_id}/doc.loro"))
        .expect("initial snapshot stored");

    // Edit the board on the web editor without waiting for Event::Tick.
    let state = guest.ui_state(false, false);
    guest.dispatch(Event::Run(Action::SelectAll), &state);
    guest.dispatch(Event::Run(Action::Nudge(10, 20)), &guest.ui_state(false, false));

    assert!(guest.unsent_changes());
    assert_eq!(sync::status_note(&guest).as_deref(), Some("Not synced yet"));

    let fx = guest.flush();
    let doc_bytes = fx
        .iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { board, to: None, bytes }) if board == &board_id && !bytes.is_empty() => {
                Some(bytes.clone())
            }
            _ => None,
        })
        .expect("flush must emit net::Out::Doc");
    let snap_after = guest_store
        .read(&format!("boards/{board_id}/doc.loro"))
        .expect("updated snapshot stored");
    assert_ne!(snap_after, snap_before, "flush must persist new snapshot");
    let persisted = Board::from_snapshot(&snap_after, 99).unwrap();
    let item = persisted.get("r1").unwrap();
    assert_eq!(item.x, guest.board().unwrap().get("r1").unwrap().x);
    // Until a peer actually confirms the version, unsent_changes stays true (even though flush handed bytes to transport).
    assert!(guest.unsent_changes());
    assert_eq!(sync::status_note(&guest).as_deref(), Some("Not synced yet"));

    // Second flush and subsequent ticks with no new edits must not duplicate-send Doc.
    assert!(guest.flush().is_empty());
    let tick_fx = sync::tick(&mut guest);
    assert!(
        !tick_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "tick must not duplicate-send already-sent doc while waiting for ack: {tick_fx:?}"
    );
    assert!(guest.unsent_changes());

    // Owner receives the update and confirms its new version back via Join -> DocHello.
    let owner_fx = sync::on_net(
        &mut owner,
        net::In::DocUpdate { board: board_id.clone(), node: guest_node, bytes: doc_bytes },
    );
    let ack_ver = owner_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Join { board, version, .. }) if board == board_id && !version.is_empty() => {
                Some(version)
            }
            _ => None,
        })
        .expect("owner confirms imported version via Out::Join");
    let ack_fx = sync::on_net(
        &mut guest,
        net::In::DocHello { board: board_id, node: owner_node, version: ack_ver },
    );
    assert!(
        !ack_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "confirming DocHello must not echo Doc back: {ack_fx:?}"
    );
    assert!(ack_fx.contains(&Effect::View));
    assert!(!guest.unsent_changes());
    assert_eq!(sync::status_note(&guest), None);

    // Viewer flush never emits Doc.
    let (_o2, _os2, _od2, mut viewer, _vs, _vd, _bid2, _l2) =
        setup_owner_and_guest(access::Role::Viewer, Capabilities::viewer());
    assert!(
        !viewer
            .flush()
            .iter()
            .any(|e| matches!(e, Effect::Net(net::Out::Doc { .. })))
    );
}

#[test]
fn offline_edits_survive_reload_and_merge_after_hello_exchange() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, link_url) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    // Disconnect both sides.
    let _ = sync::on_net(&mut guest, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    let _ = sync::on_net(&mut owner, net::In::PeerDown { board: board_id.clone(), node: guest_node.clone() });

    // Guest edits offline and flushes before closing tab.
    guest.dispatch(Event::Run(Action::SelectAll), &guest.ui_state(false, false));
    guest.dispatch(Event::Run(Action::Nudge(30, 40)), &guest.ui_state(false, false));
    assert!(guest.unsent_changes());
    let _ = guest.flush();
    // Still unsent because no peer was connected to receive the broadcast!
    assert!(guest.unsent_changes());
    assert_eq!(sync::status_note(&guest).as_deref(), Some("Not synced yet"));

    // Owner makes a concurrent edit (duplicates the item).
    owner.dispatch(Event::Run(Action::SelectAll), &owner.ui_state(false, false));
    owner.dispatch(Event::Run(Action::Duplicate), &owner.ui_state(false, false));
    assert_eq!(owner.board().unwrap().items().len(), 2);

    // Simulate guest browser tab reload using the same Store and Device.
    let mut reloaded = make_core(guest_store.clone(), guest_dev.clone(), 3, Capabilities::web_editor());
    let _ = sync::open_link(&mut reloaded, &link_url);
    let _ = sync::on_net(
        &mut reloaded,
        net::In::Started { board: board_id.clone(), node: guest_node.clone(), ticket: guest_node.clone() },
    );
    assert!(reloaded.unsent_changes(), "unsent_changes must survive tab reload");
    assert_eq!(sync::status_note(&reloaded).as_deref(), Some("Not synced yet"));

    // Reconnect and exchange hellos in both directions.
    let _ = sync::on_net(&mut reloaded, net::In::PeerUp { board: board_id.clone(), node: owner_node.clone(), user: net::PeerUser::default() });
    let _ = sync::on_net(&mut owner, net::In::PeerUp { board: board_id.clone(), node: guest_node.clone(), user: net::PeerUser::default() });

    let owner_ver = owner.board().unwrap().version();
    let guest_ver = reloaded.board().unwrap().version();

    let guest_reply = sync::on_net(
        &mut reloaded,
        net::In::DocHello { board: board_id.clone(), node: owner_node.clone(), version: owner_ver },
    );
    let owner_reply = sync::on_net(
        &mut owner,
        net::In::DocHello { board: board_id.clone(), node: guest_node.clone(), version: guest_ver },
    );

    let guest_updates = guest_reply
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("guest sends missing updates");
    let owner_updates = owner_reply
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("owner sends missing updates");

    let owner_import = sync::on_net(&mut owner, net::In::DocUpdate { board: board_id.clone(), node: guest_node, bytes: guest_updates });
    let _ = sync::on_net(&mut reloaded, net::In::DocUpdate { board: board_id.clone(), node: owner_node.clone(), bytes: owner_updates });
    // Before owner's version confirmation reaches reloaded, reloaded still considers its edit unconfirmed.
    assert!(reloaded.unsent_changes());
    let owner_ack = owner_import
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Join { board, version, .. }) if board == board_id && !version.is_empty() => {
                Some(version)
            }
            _ => None,
        })
        .expect("owner emits version confirmation");
    let _ = sync::on_net(
        &mut reloaded,
        net::In::DocHello { board: board_id, node: owner_node, version: owner_ack },
    );

    assert!(sync::same_version(
        &owner.board().unwrap().version(),
        &reloaded.board().unwrap().version(),
    ));
    let mut owner_items = owner.board().unwrap().items();
    let mut guest_items = reloaded.board().unwrap().items();
    owner_items.sort_by(|a, b| a.id.cmp(&b.id));
    guest_items.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(owner_items, guest_items);
    assert_eq!(owner.board().unwrap().get("r1").unwrap().x, reloaded.board().unwrap().get("r1").unwrap().x);
    assert_eq!(reloaded.board().unwrap().items().len(), 2);
    assert!(!reloaded.unsent_changes());
    assert_eq!(sync::status_note(&reloaded), None);

    // Reloading a synced multi-peer board with no new edits must keep unsent_changes() == false
    // even if Loro encodes its HashMap version vector in a different peer order.
    let mut reloaded_synced = make_core(guest_store, guest_dev, 9, Capabilities::web_editor());
    let _ = sync::open_link(&mut reloaded_synced, &link_url);
    assert!(!reloaded_synced.unsent_changes());
    assert_eq!(sync::status_note(&reloaded_synced), None);
}

#[test]
fn demoted_to_viewer_while_offline_discards_edits_refetches_and_shows_notice() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, link_url) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();
    let original_x = owner.board().unwrap().get("r1").unwrap().x;

    // Guest goes offline, moves r1, runs a tick, and flushes to storage.
    let _ = sync::on_net(&mut guest, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    guest.dispatch(Event::Run(Action::SelectAll), &guest.ui_state(false, false));
    guest.dispatch(Event::Run(Action::Nudge(100, 0)), &guest.ui_state(false, false));
    assert_ne!(guest.board().unwrap().get("r1").unwrap().x, original_x);
    let _ = sync::tick(&mut guest);
    assert!(guest.unsent_changes(), "offline tick must not clear unsent_changes");
    let _ = guest.flush();
    assert!(guest.unsent_changes());

    // Simulate reload while still offline, plus a tick before the demotion record arrives.
    let mut guest = make_core(guest_store.clone(), guest_dev.clone(), 4, Capabilities::web_editor());
    let _ = sync::open_link(&mut guest, &link_url);
    let _ = sync::tick(&mut guest);
    assert!(guest.unsent_changes());

    // Owner demotes guest to Viewer while guest was away.
    let demote_fx = access::set_guest_role(&mut owner, &board_id, &guest_node, access::Role::Viewer).unwrap();
    let rec_bytes = demote_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner sends demotion record");

    // Guest receives the demotion access record.
    let access_fx = guest.dispatch(
        Event::Net(net::In::Access {
            board: board_id.clone(),
            node: owner_node.clone(),
            bytes: rec_bytes,
        }),
        &Default::default(),
    );

    assert!(
        access_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Join { board, version, .. }) if board == &board_id && version.is_empty()
        )),
        "demoted guest must re-join with an empty version vector: {access_fx:?}"
    );
    assert!(
        access_fx.iter().any(|e| matches!(
            e,
            Effect::Notice(m) if m == "Your changes made offline were not saved because your access changed."
        )),
        "demoted guest must receive discard notice: {access_fx:?}"
    );
    assert!(guest.board().is_none(), "discarded local board is cleared until peer snapshot arrives");

    // Owner responds to empty-version DocHello with authoritative snapshot.
    let hello_fx = sync::on_net(
        &mut owner,
        net::In::DocHello { board: board_id.clone(), node: guest_node, version: Vec::new() },
    );
    let snap = hello_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .unwrap();
    let _ = sync::on_net(&mut guest, net::In::DocUpdate { board: board_id, node: owner_node, bytes: snap });

    assert!(sync::same_version(
        &guest.board().unwrap().version(),
        &owner.board().unwrap().version(),
    ));
    assert_eq!(guest.board().unwrap().get("r1").unwrap().x, original_x);
    assert!(!guest.unsent_changes());
}

#[test]
fn editor_with_offline_edits_does_not_discard_when_unrelated_access_rev_arrives() {
    let (mut owner, _os, owner_dev, mut guest, _gs, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();
    let original_x = owner.board().unwrap().get("r1").unwrap().x;

    let _ = sync::on_net(&mut guest, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    guest.dispatch(Event::Run(Action::SelectAll), &guest.ui_state(false, false));
    guest.dispatch(Event::Run(Action::Nudge(50, 0)), &guest.ui_state(false, false));
    assert!(guest.unsent_changes());
    let moved_x = guest.board().unwrap().get("r1").unwrap().x;
    assert_ne!(moved_x, original_x);

    // Owner creates another link (rev+1), guest is still Editor.
    let rev_fx = access::create_link(&mut owner, &board_id, access::Role::Viewer, false).unwrap();
    let rec_bytes = rev_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner broadcasts rev+1");

    let fx = guest.dispatch(
        Event::Net(net::In::Access { board: board_id, node: owner_node, bytes: rec_bytes }),
        &Default::default(),
    );
    assert!(!fx.iter().any(|e| matches!(e, Effect::Notice(_))));
    assert_eq!(guest.board().unwrap().get("r1").unwrap().x, moved_x);
    assert!(guest.unsent_changes());
}

#[test]
fn removed_while_offline_with_unsent_edits_deletes_local_doc_and_pending_blobs() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    let _ = sync::on_net(&mut guest, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    let png = patterned_png(32, 24, 0);
    let _ = guest.dispatch(
        Event::File { purpose: "add-media".into(), name: "offline.png".into(), bytes: png },
        &guest.ui_state(false, false),
    );
    let _ = guest.flush();
    let pending = guest.pending_uploads();
    assert_eq!(pending.len(), 1);
    let blob_hash = pending[0].clone();
    assert!(guest_store.read(&format!("boards/{board_id}/doc.loro")).is_some());
    assert!(guest_store.read(&format!("boards/{board_id}/blobs/{blob_hash}")).is_some());
    assert!(guest_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_some());

    // Owner removes guest while offline.
    let rm_fx = access::remove_guest(&mut owner, &board_id, &guest_node).unwrap();
    let rm_bytes = rm_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner sends removal record");

    let access_fx = guest.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node, bytes: rm_bytes }),
        &Default::default(),
    );
    assert!(access_fx.contains(&Effect::BoardChanged));
    assert!(
        access_fx.iter().any(|e| matches!(
            e,
            Effect::Notice(m) if m == "Your changes made offline were not saved because your access changed."
        )),
        "expected unsent-changes notice on removal: {access_fx:?}"
    );
    assert!(guest.board().is_none(), "removed board must be hidden");
    assert!(!guest.board_visible());
    assert!(guest.panel(Panel::Share).is_some());
    assert!(guest_store.read(&format!("boards/{board_id}/doc.loro")).is_none());
    assert!(guest_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_none());
    assert!(guest_store.read(&format!("boards/{board_id}/synced-version.bin")).is_none());
    assert!(guest_store.read(&format!("boards/{board_id}/blobs/{blob_hash}")).is_none());
    assert!(guest.pending_uploads().is_empty());
}

#[test]
fn heic_is_kept_as_original_and_malformed_heic_is_refused_without_hitting_avif_or_mp4() {
    for brand in [
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
    ] {
        let bytes = ftyp_box(brand, &[b"mif1"]);
        let (mime, _, _) = library::sniff_mime_and_dims(&bytes);
        assert_eq!(mime, "image/heic", "brand {:?}", std::str::from_utf8(brand));
        assert!(library::is_supported_media_mime(&mime));
    }

    // AVIF (direct brand and mif1+avif compatible brand) and MP4 are NOT misclassified as HEIC.
    assert_eq!(library::sniff_mime_and_dims(&ftyp_box(b"avif", &[b"mif1"])).0, "image/avif");
    assert_eq!(library::sniff_mime_and_dims(&ftyp_box(b"avis", &[b"mif1"])).0, "image/avif");
    assert_eq!(library::sniff_mime_and_dims(&ftyp_box(b"mif1", &[b"avif", b"miaf"])).0, "image/avif");
    assert_eq!(library::sniff_mime_and_dims(&ftyp_box(b"isom", &[b"mp42"])).0, "video/mp4");
    assert!(library::is_supported_media_mime("image/avif"));
    assert!(library::is_supported_media_mime("video/mp4"));

    // A HEIC without a readable primary item (header only) is refused across Event::File,
    // Event::Drop, replace_with_file, and finish_fetch instead of placed at an invented size.
    let mut core = make_core(MemStore::default(), FakeDevice::new(3, "Dev"), 1, Capabilities::all());
    let _ = library::create(&mut core, "Test", "");
    let heic = ftyp_box(b"heic", &[b"mif1"]);

    let file_fx = core.dispatch(
        Event::File { purpose: "add-media".into(), name: "photo.heic".into(), bytes: heic.clone() },
        &core.ui_state(false, false),
    );
    assert!(file_fx.iter().any(|e| matches!(e, Effect::Error(m) if m == "Unsupported media format")));
    assert!(core.board().unwrap().items().is_empty());

    let drop_fx = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![DropItem {
                local_files: vec![DropFile { name: "photo.heic".into(), bytes: heic.clone() }],
                ..Default::default()
            }],
            ..Default::default()
        }),
        &core.ui_state(false, false),
    );
    assert!(drop_fx.iter().any(|e| matches!(e, Effect::Error(m) if m == "Unsupported media format")));
    assert!(core.board().unwrap().items().is_empty());

    // Fetch path refuses HEIC too.
    let req_fx = media::request_url(&mut core, "https://example.com/photo.heic", ref_editor::Kind::Image).unwrap();
    let purpose = req_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Fetch { purpose, .. } => Some(purpose),
            _ => None,
        })
        .unwrap();
    let fetch_fx = media::finish_fetch(&mut core, &purpose, "photo.heic", heic.clone());
    assert!(fetch_fx.iter().any(|e| matches!(e, Effect::Error(_))));
    assert!(core.board().unwrap().items().is_empty());

    // Replace-media path refuses HEIC too.
    let png = solid_png(16, 16, [20, 40, 60, 255]);
    core.dispatch(
        Event::File { purpose: "add-media".into(), name: "ok.png".into(), bytes: png },
        &core.ui_state(false, false),
    );
    assert_eq!(core.board().unwrap().items().len(), 1);
    let orig_asset = core.board().unwrap().items()[0].asset.clone();
    let _ = media::start_replace(&mut core);
    let replace_fx = media::replace_with_file(&mut core, "photo.heic", heic);
    assert!(replace_fx.iter().any(|e| matches!(e, Effect::Error(m) if m == "Unsupported media format")));
    assert_eq!(core.board().unwrap().items()[0].asset, orig_asset);

    // A real HEIC (primary item 120 × 80 turned 90°) is stored byte for byte at its upright size.
    let heic = heif_still(b"heic", 120, 80, 1);
    assert_eq!(library::sniff_mime_and_dims(&heic), ("image/heic".into(), 80., 120.));
    let fx = core.dispatch(
        Event::File { purpose: "add-media".into(), name: "photo.heic".into(), bytes: heic.clone() },
        &core.ui_state(false, false),
    );
    assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
    let hash = blake3::hash(&heic).to_hex().to_string();
    let placed = core.board().unwrap().items().into_iter().find(|n| n.asset.as_deref() == Some(hash.as_str())).cloned();
    let placed = placed.expect("HEIC placed");
    assert!((placed.height / placed.width - 1.5).abs() < 1e-6, "{}x{}", placed.width, placed.height);
}

/// Minimal HEIF still: `ftyp`, then `meta` with `pitm` → item 1 → `ispe` (+ `irot`).
fn heif_still(brand: &[u8; 4], w: u32, h: u32, irot: u8) -> Vec<u8> {
    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
    }
    let ispe = bx(b"ispe", &[&[0u8; 4][..], &w.to_be_bytes(), &h.to_be_bytes()].concat());
    let ipco = bx(b"ipco", &[ispe, bx(b"irot", &[irot])].concat());
    let ipma = bx(b"ipma", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2, 0x81, 0x82]);
    let pitm = bx(b"pitm", &[0, 0, 0, 0, 0, 1]);
    let meta = bx(b"meta", &[&[0u8; 4][..], &pitm, &bx(b"iprp", &[ipco, ipma].concat())].concat());
    [ftyp_box(brand, &[b"mif1"]), meta].concat()
}

#[test]
fn exif_orientation_swaps_sniffed_dimensions() {
    let normal = jpeg_with_exif_orientation(40, 20, 1);
    let rot90 = jpeg_with_exif_orientation(40, 20, 6);
    let rot270 = jpeg_with_exif_orientation(40, 20, 8);
    let rot180 = jpeg_with_exif_orientation(40, 20, 3);

    assert_eq!(library::sniff_mime_and_dims(&normal), ("image/jpeg".into(), 40.0, 20.0));
    assert_eq!(library::sniff_mime_and_dims(&rot180), ("image/jpeg".into(), 40.0, 20.0));
    assert_eq!(library::sniff_mime_and_dims(&rot90), ("image/jpeg".into(), 20.0, 40.0));
    assert_eq!(library::sniff_mime_and_dims(&rot270), ("image/jpeg".into(), 20.0, 40.0));
}

#[test]
fn prime_dhash_skips_decoder_in_store_blob() {
    let mut core = make_core(MemStore::default(), FakeDevice::new(4, "Dev"), 1, Capabilities::web_editor());
    let _ = library::create_fixture(&mut core, "Media", vec![]);

    let png = patterned_png(64, 48, 0);
    let hash = blake3::hash(&png).to_hex().to_string();
    let expected_dhash = dedup::dhash_from_bytes(&png);
    assert!(expected_dhash.is_some());

    core.prime_dhash(hash.clone(), expected_dhash);
    let before = dedup::dhash_decode_count();
    let asset = library::store_blob(&mut core, "primed.png", &png).unwrap();
    let after = dedup::dhash_decode_count();
    assert_eq!(after, before, "store_blob must not decode after prime_dhash");
    assert_eq!(asset.id, hash);
    assert_eq!(asset.dhash, expected_dhash);

    // Priming None (e.g. solid image) also skips decoding.
    let solid = solid_png(16, 16, [255, 0, 0, 255]);
    let solid_hash = blake3::hash(&solid).to_hex().to_string();
    core.prime_dhash(solid_hash, None);
    let before_solid = dedup::dhash_decode_count();
    let solid_asset = library::store_blob(&mut core, "solid.png", &solid).unwrap();
    assert_eq!(dedup::dhash_decode_count(), before_solid);
    assert_eq!(solid_asset.dhash, None);

    // Without priming, store_blob decodes once.
    let unprimed = patterned_png(64, 48, 1);
    let before_unprimed = dedup::dhash_decode_count();
    let unprimed_asset = library::store_blob(&mut core, "unprimed.png", &unprimed).unwrap();
    assert_eq!(dedup::dhash_decode_count(), before_unprimed + 1);
    assert!(unprimed_asset.dhash.is_some());
}

#[test]
fn a_local_board_pins_every_original_it_references() {
    let mut core = make_core(MemStore::default(), FakeDevice::new(6, "Web"), 1, Capabilities::web_editor());
    let mut img = place(Tool::Rectangle, [0., 0.], 1.0, 0).unwrap();
    img.id = "local-1".into();
    img.kind = ref_editor::Kind::Image;
    img.asset = Some("dd".repeat(32));
    let _ = library::create_fixture(&mut core, "Local", vec![img]);
    // Nothing else ever holds a copy, so nothing is pending, yet the original must never be evicted.
    assert!(core.pending_uploads().is_empty());
    assert_eq!(core.unreplicated_blobs(), vec!["dd".repeat(32)]);
}

#[test]
fn media_bytes_off_never_reads_blobs_during_add_arrange_or_duplicate_notice() {
    let store = MemStore {
        files: Rc::new(RefCell::new(BTreeMap::new())),
        panic_on_blob_read: true,
        ..Default::default()
    };
    let mut core = make_core(store, FakeDevice::new(5, "Web"), 1, Capabilities::web_editor());
    assert!(!core.capabilities().media_bytes);

    // Seed a board with one remote image whose blob is NOT readable and has no cached dhash.
    let mut remote_img = place(Tool::Rectangle, [0., 0.], 1.0, 0).unwrap();
    remote_img.id = "remote-1".into();
    remote_img.kind = ref_editor::Kind::Image;
    remote_img.asset = Some("cc".repeat(32));
    let _ = library::create_fixture(&mut core, "WebBoard", vec![remote_img]);

    let img_a = patterned_png(80, 60, 0);
    let img_a_small = patterned_png(40, 30, 0);
    let hash_a = blake3::hash(&img_a).to_hex().to_string();
    let hash_a_small = blake3::hash(&img_a_small).to_hex().to_string();
    core.prime_dhash(hash_a.clone(), dedup::dhash_from_bytes(&img_a));
    core.prime_dhash(hash_a_small, dedup::dhash_from_bytes(&img_a_small));

    // Add first image (must not read blobs).
    let fx1 = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![DropItem {
                local_files: vec![DropFile { name: "a.png".into(), bytes: img_a }],
                ..Default::default()
            }],
            ..Default::default()
        }),
        &core.ui_state(false, false),
    );
    assert!(!fx1.iter().any(|e| matches!(e, Effect::Error(_))));

    // Add near-duplicate image -> duplicate warning toast works from primed dhashes without reading any blob!
    let fx2 = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![DropItem {
                local_files: vec![DropFile { name: "a_small.png".into(), bytes: img_a_small }],
                ..Default::default()
            }],
            ..Default::default()
        }),
        &core.ui_state(false, false),
    );
    assert!(!fx2.iter().any(|e| matches!(e, Effect::Error(_))));
    assert!(
        core.panel(Panel::Toasts)
            .is_some_and(|t| format!("{t:?}").contains("Already on this board")),
        "duplicate notice must still fire from known hashes when media_bytes is off"
    );

    // Arrange (grid and colour), select_duplicates, and library::blob must not read blobs.
    core.dispatch(Event::Run(Action::SelectAll), &core.ui_state(false, false));
    let _ = arrange::run(&mut core, arrange::Layout::Grid);
    let _ = arrange::run(&mut core, arrange::Layout::Color);
    let _ = dedup::select_duplicates(&mut core);
    assert_eq!(library::blob(&core, &hash_a), None);
}

#[test]
fn pending_uploads_survive_reload_and_clear_on_blob_served() {
    let (_owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, link_url) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();

    assert!(guest.pending_uploads().is_empty());
    assert_eq!(sync::status_note(&guest), None);

    let img1 = patterned_png(48, 36, 0);
    let img2 = patterned_png(48, 36, 1);
    let h1 = blake3::hash(&img1).to_hex().to_string();
    let h2 = blake3::hash(&img2).to_hex().to_string();

    let _ = library::store_blob(&mut guest, "one.png", &img1).unwrap();
    assert_eq!(guest.pending_uploads(), vec![h1.clone()]);
    assert_eq!(sync::status_note(&guest).as_deref(), Some("Sending 1 image…"));
    assert!(guest_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_some());

    let _ = library::store_blob(&mut guest, "two.png", &img2).unwrap();
    let mut expected = vec![h1.clone(), h2.clone()];
    expected.sort();
    assert_eq!(guest.pending_uploads(), expected);
    assert_eq!(sync::status_note(&guest).as_deref(), Some("Sending 2 images…"));

    // Reload into a fresh Core sharing the same Store: pending set persists.
    let mut reloaded = make_core(guest_store.clone(), guest_dev, 5, Capabilities::web_editor());
    let _ = sync::open_link(&mut reloaded, &link_url);
    assert_eq!(reloaded.pending_uploads(), expected);
    assert_eq!(sync::status_note(&reloaded).as_deref(), Some("Sending 2 images…"));

    // A device without a serving role (view-only guest, unknown node) read h1 and left: still pending.
    let fx0 = reloaded.dispatch(
        Event::Net(net::In::BlobServed { board: board_id.clone(), hash: h1.clone(), node: "ab".repeat(32) }),
        &Default::default(),
    );
    assert!(fx0.is_empty(), "{fx0:?}");
    assert_eq!(reloaded.pending_uploads(), expected);
    // On a shared board the store pins exactly what no serving peer or Keeper holds yet.
    assert_eq!(reloaded.unreplicated_blobs(), expected);

    // First BlobServed removes h1.
    let fx1 = reloaded.dispatch(
        Event::Net(net::In::BlobServed {
            board: board_id.clone(),
            hash: h1,
            node: owner_node.clone(),
        }),
        &Default::default(),
    );
    assert!(fx1.contains(&Effect::View));
    assert_eq!(reloaded.pending_uploads(), vec![h2.clone()]);
    assert_eq!(sync::status_note(&reloaded).as_deref(), Some("Sending 1 image…"));

    // Second BlobServed empties the set and removes pending-blobs.json.
    let fx2 = reloaded.dispatch(
        Event::Net(net::In::BlobServed {
            board: board_id.clone(),
            hash: h2,
            node: owner_node,
        }),
        &Default::default(),
    );
    assert!(fx2.contains(&Effect::View));
    assert!(reloaded.pending_uploads().is_empty());
    assert_eq!(sync::status_note(&reloaded), None);
    assert!(guest_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_none());
}

#[test]
fn accepts_file_and_media_limits_enforce_size_count_pixels_and_board_files() {
    let mut core = make_core(MemStore::default(), FakeDevice::new(6, "Phone"), 1, Capabilities::web_editor());
    let _ = library::create_fixture(&mut core, "PhoneBoard", vec![]);
    core.set_media_limits(MediaLimits {
        max_file_bytes: 32 * 1024 * 1024,
        max_files: 2,
        max_pixels: 1_000,
    });

    // Size limit names desktop app when over reduced web limit.
    assert_eq!(core.accepts_file("ok.png", 1024), Ok(()));
    for name in ["photo.heic", "photo.HEIF", "logo.svg", "favicon.ico"] {
        assert_eq!(core.accepts_file(name, 1024), Ok(()), "{name}");
    }
    let err_size = core.accepts_file("huge.png", 33 * 1024 * 1024).unwrap_err();
    assert!(err_size.contains("32 MB") && err_size.contains("desktop app"), "{err_size}");

    // A board file on web can only join the open board as a page; with no board open it is refused (!caps.library).
    assert_eq!(core.accepts_file("ref.pur", 1024), Ok(()));
    let home = make_core(MemStore::default(), FakeDevice::new(7, "Phone"), 1, Capabilities::web_editor());
    let err_board = home.accepts_file("ref.pur", 1024).unwrap_err();
    assert!(err_board.contains("desktop app"), "{err_board}");

    // Unsupported non-media extension refused before reading.
    assert_eq!(core.accepts_file("readme.txt", 100).unwrap_err(), "Unsupported media format");

    // Dropping a .pur file on web offers only "into this board" (no library for a new board) and never replaces the board.
    let board_id_before = core.board_id().unwrap().to_owned();
    let pur_fx = core.dispatch(
        Event::File { purpose: "drop".into(), name: "ref.pur".into(), bytes: b"not-a-pur".to_vec() },
        &core.ui_state(false, false),
    );
    assert!(!pur_fx.iter().any(|e| matches!(e, Effect::Error(_))));
    let dialog = core.panel(ref_core::ui::Panel::ImportChoice).expect("page choice dialog");
    assert!(dialog.find("import-choice:current").is_some() && dialog.find("import-choice:board").is_none());
    assert_eq!(core.board_id(), Some(board_id_before.as_str()));

    // The pixel limit bounds derived decodes only: a 50x50 original (2500 > 1000 px) is admitted
    // at its real size, while a malformed header is refused instead of placed at an invented size.
    let big_px = solid_png(50, 50, [10, 20, 30, 255]);
    let px_fx = core.dispatch(
        Event::File { purpose: "add-media".into(), name: "big_px.png".into(), bytes: big_px.clone() },
        &core.ui_state(false, false),
    );
    assert!(!px_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{px_fx:?}");
    let placed = core.board().unwrap().items()[0].clone();
    assert_eq!((placed.width, placed.height), (50., 50.));
    let bad_fx = core.dispatch(
        Event::File { purpose: "add-media".into(), name: "bad.png".into(), bytes: big_px[..20].to_vec() },
        &core.ui_state(false, false),
    );
    assert!(bad_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{bad_fx:?}");
    assert_eq!(core.board().unwrap().items().len(), 1);

    // Batch count limit (3 files > max_files 2) refused naming desktop app.
    let p1 = solid_png(10, 10, [10, 0, 0, 255]);
    let p2 = solid_png(10, 10, [0, 10, 0, 255]);
    let p3 = solid_png(10, 10, [0, 0, 10, 255]);
    let batch_fx = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![
                DropItem { local_files: vec![DropFile { name: "1.png".into(), bytes: p1 }], ..Default::default() },
                DropItem { local_files: vec![DropFile { name: "2.png".into(), bytes: p2 }], ..Default::default() },
                DropItem { local_files: vec![DropFile { name: "3.png".into(), bytes: p3 }], ..Default::default() },
            ],
            ..Default::default()
        }),
        &core.ui_state(false, false),
    );
    assert!(
        batch_fx.iter().any(|e| matches!(e, Effect::Error(m) if m.contains('2') && m.contains("desktop app"))),
        "expected file-count limit error naming desktop app: {batch_fx:?}"
    );
    assert_eq!(core.board().unwrap().items().len(), 1);

    // Within limits (2 small images) succeeds.
    let p1 = solid_png(10, 10, [10, 0, 0, 255]);
    let p2 = solid_png(10, 10, [0, 10, 0, 255]);
    let ok_fx = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![
                DropItem { local_files: vec![DropFile { name: "1.png".into(), bytes: p1 }], ..Default::default() },
                DropItem { local_files: vec![DropFile { name: "2.png".into(), bytes: p2 }], ..Default::default() },
            ],
            ..Default::default()
        }),
        &core.ui_state(false, false),
    );
    assert!(!ok_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{ok_fx:?}");
    assert_eq!(core.board().unwrap().items().len(), 3);
}

#[test]
fn removed_desktop_member_keeps_local_board_and_blobs_and_clears_markers() {
    let (mut owner, _os, owner_dev, mut member, member_store, member_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::all());
    let owner_node = owner_dev.node_id();
    let member_node = member_dev.node_id();

    // Desktop member adds an image (leaves a pending upload and local edits) while offline.
    let _ = sync::on_net(&mut member, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    let png = patterned_png(32, 24, 2);
    let _ = member.dispatch(
        Event::File { purpose: "add-media".into(), name: "keep.png".into(), bytes: png },
        &member.ui_state(false, false),
    );
    let _ = member.flush();
    let pending = member.pending_uploads();
    assert_eq!(pending.len(), 1);
    let blob_hash = pending[0].clone();

    // Owner removes desktop member.
    let rm_fx = access::remove_guest(&mut owner, &board_id, &member_node).unwrap();
    let rm_bytes = rm_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == member_node => Some(bytes),
            _ => None,
        })
        .expect("owner sends removal record");

    let fx = member.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node, bytes: rm_bytes }),
        &Default::default(),
    );
    assert!(!fx.iter().any(|e| matches!(
        e,
        Effect::Notice(m) if m.contains("not saved")
    )));
    // Library device keeps doc.loro and blob files, and clears only the sync marker files.
    assert!(member_store.read(&format!("boards/{board_id}/doc.loro")).is_some());
    assert!(member_store.read(&format!("boards/{board_id}/blobs/{blob_hash}")).is_some());
    assert!(member_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_none());
    assert!(member_store.read(&format!("boards/{board_id}/synced-version.bin")).is_none());
    assert!(member_store.read(&format!("boards/{board_id}/remote-version.bin")).is_none());
    assert!(member.pending_uploads().is_empty());
}

#[test]
fn removed_web_guest_with_pending_upload_alone_does_not_delete_doc() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    // Store a blob directly with no unsent document edits.
    let png = patterned_png(24, 24, 3);
    let _ = library::store_blob(&mut guest, "orphan.png", &png).unwrap();
    assert_eq!(guest.pending_uploads().len(), 1);
    assert!(!guest.unsent_changes());

    let rm_fx = access::remove_guest(&mut owner, &board_id, &guest_node).unwrap();
    let rm_bytes = rm_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .unwrap();

    let fx = guest.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node, bytes: rm_bytes }),
        &Default::default(),
    );
    assert!(!fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("not saved"))));
    assert!(guest_store.read(&format!("boards/{board_id}/doc.loro")).is_some());
    assert!(guest_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_none());
}

#[test]
fn demoted_to_viewer_in_real_reconnect_order_peer_up_doc_hello_then_access() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, link_url) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();
    let original_x = owner.board().unwrap().get("r1").unwrap().x;

    // Guest goes offline, moves r1, and flushes.
    let _ = sync::on_net(&mut guest, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    guest.dispatch(Event::Run(Action::SelectAll), &guest.ui_state(false, false));
    guest.dispatch(Event::Run(Action::Nudge(100, 0)), &guest.ui_state(false, false));
    assert_ne!(guest.board().unwrap().get("r1").unwrap().x, original_x);
    let _ = guest.flush();

    // Reload while offline.
    let mut guest = make_core(guest_store.clone(), guest_dev.clone(), 4, Capabilities::web_editor());
    let _ = sync::open_link(&mut guest, &link_url);
    assert!(guest.unsent_changes());

    // Owner demotes guest to Viewer while guest was away.
    let demote_fx = access::set_guest_role(&mut owner, &board_id, &guest_node, access::Role::Viewer).unwrap();
    let rec_bytes = demote_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner sends demotion record");

    // Real reconnect order: PeerUp -> DocHello (guest replies with edits and advances `sent`/`synced`) -> Access.
    let _ = sync::on_net(
        &mut guest,
        net::In::PeerUp { board: board_id.clone(), node: owner_node.clone(), user: net::PeerUser::default() },
    );
    let owner_ver = owner.board().unwrap().version();
    let hello_reply = sync::on_net(
        &mut guest,
        net::In::DocHello { board: board_id.clone(), node: owner_node.clone(), version: owner_ver },
    );
    // Guest tried to send its edits to owner, which owner drops because guest is already Viewer.
    let sent_doc = hello_reply
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("guest replies to DocHello before Access arrives");
    let owner_drop = sync::on_net(
        &mut owner,
        net::In::DocUpdate { board: board_id.clone(), node: guest_node.clone(), bytes: sent_doc },
    );
    assert!(owner_drop.is_empty(), "owner must drop updates from demoted viewer");
    assert!(guest.unsent_changes(), "DocHello with older owner version must not mark local edits confirmed");

    // Now the Access demotion record arrives.
    let access_fx = guest.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_bytes }),
        &Default::default(),
    );
    assert!(
        access_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Join { board, version, .. }) if board == &board_id && version.is_empty()
        )),
        "demoted guest must drop local doc and re-join with empty version even after DocHello: {access_fx:?}"
    );
    assert!(
        access_fx.iter().any(|e| matches!(
            e,
            Effect::Notice(m) if m == "Your changes made offline were not saved because your access changed."
        )),
        "demoted guest must still get notice from remote-import marker: {access_fx:?}"
    );
    assert!(guest.board().is_none());

    // Owner sends authoritative snapshot on empty-version DocHello -> guest matches owner.
    let snap = sync::on_net(
        &mut owner,
        net::In::DocHello { board: board_id.clone(), node: guest_node, version: Vec::new() },
    )
    .into_iter()
    .find_map(|e| match e {
        Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
        _ => None,
    })
    .unwrap();
    let _ = sync::on_net(&mut guest, net::In::DocUpdate { board: board_id, node: owner_node, bytes: snap });
    assert_eq!(guest.board().unwrap().get("r1").unwrap().x, original_x);
}

#[test]
fn demoted_editor_with_no_local_changes_refetches_without_false_notice() {
    let (mut owner, _os, owner_dev, mut guest, _gs, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    let demote_fx = access::set_guest_role(&mut owner, &board_id, &guest_node, access::Role::Viewer).unwrap();
    let rec_bytes = demote_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .unwrap();

    let access_fx = guest.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node, bytes: rec_bytes }),
        &Default::default(),
    );
    assert!(access_fx.iter().any(|e| matches!(
        e,
        Effect::Net(net::Out::Join { board, version, .. }) if board == &board_id && version.is_empty()
    )));
    assert!(
        !access_fx.iter().any(|e| matches!(e, Effect::Notice(_))),
        "no local changes -> must not show offline-changes-not-saved notice: {access_fx:?}"
    );
}

#[test]
fn pending_uploads_prune_on_undo_and_never_readd_confirmed_hashes() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    let sync_guest_to_owner = |owner: &mut Core, guest: &mut Core| {
        let fx = sync::tick(guest);
        if let Some(bytes) = fx.into_iter().find_map(|e| match e {
            Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
            _ => None,
        }) {
            let ofx = sync::on_net(
                owner,
                net::In::DocUpdate { board: board_id.clone(), node: guest_node.clone(), bytes },
            );
            if let Some(ver) = ofx.into_iter().find_map(|e| match e {
                Effect::Net(net::Out::Join { version, .. }) if !version.is_empty() => Some(version),
                _ => None,
            }) {
                let _ = sync::on_net(
                    guest,
                    net::In::DocHello { board: board_id.clone(), node: owner_node.clone(), version: ver },
                );
            }
        }
    };

    // 1. Add image via Event::File, then Undo before peer fetches it -> pending upload is pruned.
    let img_undo = patterned_png(32, 24, 4);
    let _ = guest.dispatch(
        Event::File { purpose: "add-media".into(), name: "undo.png".into(), bytes: img_undo },
        &guest.ui_state(false, false),
    );
    assert_eq!(guest.pending_uploads().len(), 1);
    let _ = guest.dispatch(Event::Run(Action::Undo), &guest.ui_state(false, false));
    assert!(guest.pending_uploads().is_empty(), "undo must prune unreferenced pending upload");
    sync_guest_to_owner(&mut owner, &mut guest);
    assert_eq!(sync::status_note(&guest), None);
    assert!(guest_store.read(&format!("boards/{board_id}/pending-blobs.json")).is_none());

    // 2. Add image, confirm via BlobServed, then paste the same image a second time -> stays empty.
    let img_dup = patterned_png(32, 24, 5);
    let h_dup = blake3::hash(&img_dup).to_hex().to_string();
    let _ = guest.dispatch(
        Event::File { purpose: "add-media".into(), name: "dup.png".into(), bytes: img_dup.clone() },
        &guest.ui_state(false, false),
    );
    assert_eq!(guest.pending_uploads(), vec![h_dup.clone()]);
    let _ = guest.dispatch(
        Event::Net(net::In::BlobServed { board: board_id.clone(), hash: h_dup.clone(), node: owner_node.clone() }),
        &Default::default(),
    );
    assert!(guest.pending_uploads().is_empty());

    // Re-add identical bytes -> must not re-add confirmed hash.
    let _ = guest.dispatch(
        Event::File { purpose: "add-media".into(), name: "dup2.png".into(), bytes: img_dup },
        &guest.ui_state(false, false),
    );
    assert!(guest.pending_uploads().is_empty(), "confirmed hash must not re-enter pending uploads");
    sync_guest_to_owner(&mut owner, &mut guest);
    assert_eq!(sync::status_note(&guest), None);
}

#[test]
fn removed_while_offline_receives_removal_record_on_peer_seen_and_handles_skipped_revs() {
    let (mut owner, _os, owner_dev, mut guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();
    let stranger_node = FakeDevice::new(99, "Stranger").node_id();

    // Guest goes offline and makes an edit.
    let _ = sync::on_net(&mut guest, net::In::PeerDown { board: board_id.clone(), node: owner_node.clone() });
    let _ = sync::on_net(&mut owner, net::In::PeerDown { board: board_id.clone(), node: guest_node.clone() });
    guest.dispatch(Event::Run(Action::SelectAll), &guest.ui_state(false, false));
    guest.dispatch(Event::Run(Action::Nudge(80, 40)), &guest.ui_state(false, false));
    let _ = guest.flush();
    assert!(guest.unsent_changes());

    // Owner makes an intermediate change (rev+1), then removes the guest (rev+2), then another change (rev+3).
    // None of those broadcast messages reach the offline guest.
    *owner_dev.now.borrow_mut() += 5_000;
    let _ = access::create_link(&mut owner, &board_id, access::Role::Viewer, false).unwrap();
    let _ = access::remove_guest(&mut owner, &board_id, &guest_node).unwrap();
    let _ = access::create_link(&mut owner, &board_id, access::Role::Viewer, false).unwrap();

    // A stranger who was never in any record gets nothing on PeerSeen.
    let stranger_fx = sync::on_net(&mut owner, net::In::PeerSeen { board: board_id.clone(), node: stranger_node });
    assert!(stranger_fx.is_empty(), "stranger must not get access record: {stranger_fx:?}");

    // Removed guest reconnects -> PeerSeen on owner sends the removal record once (no board data).
    let seen_fx = sync::on_net(&mut owner, net::In::PeerSeen { board: board_id.clone(), node: guest_node.clone() });
    let rm_bytes = seen_fx
        .iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        })
        .expect("owner sends removal record to formerly-admitted peer on PeerSeen");
    assert!(!seen_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))));

    // Duplicate PeerSeen right away does not re-send.
    let dup_fx = sync::on_net(&mut owner, net::In::PeerSeen { board: board_id.clone(), node: guest_node.clone() });
    assert!(dup_fx.is_empty(), "duplicate PeerSeen must not spam removal record: {dup_fx:?}");

    // Because an intermediate rev passed, guest asks Need { since } and owner supplies history up to removal.
    let guest_need = guest.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rm_bytes }),
        &Default::default(),
    );
    let need_bytes = guest_need
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == owner_node => Some(bytes),
            _ => None,
        })
        .expect("guest asks for missing intermediate revision");

    let hist_fx = sync::on_net(
        &mut owner,
        net::In::Access { board: board_id.clone(), node: guest_node, bytes: need_bytes },
    );
    let hist_bytes = hist_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("owner answers Need for formerly-admitted peer");

    let final_fx = guest.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node, bytes: hist_bytes }),
        &Default::default(),
    );
    assert!(
        final_fx.iter().any(|e| matches!(
            e,
            Effect::Notice(m) if m == "Your changes made offline were not saved because your access changed."
        )),
        "guest must receive offline-discard notice: {final_fx:?}"
    );
    assert!(guest.board().is_none());
    assert!(guest_store.read(&format!("boards/{board_id}/doc.loro")).is_none());
}

#[test]
fn corrupt_synced_version_recovers_cleanly_without_tick_error_loop() {
    let (_owner, _os, _owner_dev, _guest, guest_store, guest_dev, board_id, link_url) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());

    // Write garbage bytes to synced-version.bin and remote-version.bin.
    guest_store
        .write(&format!("boards/{board_id}/synced-version.bin"), &[0xff, 0xff, 0xff, 0xff, 0x01])
        .unwrap();
    guest_store
        .write(&format!("boards/{board_id}/remote-version.bin"), &[0xff, 0xfe])
        .unwrap();

    // Reloading deletes the corrupt files, falls back to current version, and never errors on tick.
    let mut reloaded = make_core(guest_store.clone(), guest_dev, 8, Capabilities::web_editor());
    let _ = sync::open_link(&mut reloaded, &link_url);
    assert!(!reloaded.unsent_changes());
    let tick_fx = sync::tick(&mut reloaded);
    assert!(
        !tick_fx.iter().any(|e| matches!(e, Effect::Error(_))),
        "corrupt synced-version.bin must not cause tick errors: {tick_fx:?}"
    );
    // The rewritten synced-version.bin is now valid.
    let rewritten = guest_store.read(&format!("boards/{board_id}/synced-version.bin")).unwrap();
    assert!(ref_editor::is_valid_version(&rewritten));
    assert!(!sync::same_version(&[0xff, 0xff, 0xff], &rewritten));
}

fn join_guest_to_owner(
    owner: &mut Core,
    owner_node: &str,
    board_id: &str,
    link_url: &str,
    device_seed: u8,
    core_seed: u64,
    name: &str,
    caps: Capabilities,
) -> (Core, FakeDevice) {
    let store = MemStore::default();
    let dev = FakeDevice::new(device_seed, name);
    let guest_node = dev.node_id();
    let mut guest = make_core(store, dev.clone(), core_seed, caps);

    let _ = sync::open_link(&mut guest, link_url);
    let _ = sync::on_net(&mut guest, net::In::Started { board: board_id.into(), node: guest_node.clone(), ticket: guest_node.clone() });
    let seen_fx = sync::on_net(&mut guest, net::In::PeerSeen { board: board_id.into(), node: owner_node.into() });
    let join_bytes = seen_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("guest sends LinkJoin");

    let admit_fx = sync::on_net(
        owner,
        net::In::Access { board: board_id.into(), node: guest_node.clone(), bytes: join_bytes },
    );
    let rec_bytes = admit_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner sends access record");

    let _ = sync::on_net(&mut guest, net::In::Access { board: board_id.into(), node: owner_node.into(), bytes: rec_bytes });
    let _ = sync::on_net(
        owner,
        net::In::PeerUp { board: board_id.into(), node: guest_node.clone(), user: net::PeerUser::default() },
    );
    let _ = sync::on_net(
        &mut guest,
        net::In::PeerUp { board: board_id.into(), node: owner_node.into(), user: net::PeerUser::default() },
    );

    // Exchange initial DocHello in both directions (matching ref-sync Ctrl::Join).
    let owner_ver = owner.board().unwrap().version();
    let _ = sync::on_net(
        &mut guest,
        net::In::DocHello { board: board_id.into(), node: owner_node.into(), version: owner_ver },
    );
    let hello_fx = sync::on_net(
        owner,
        net::In::DocHello { board: board_id.into(), node: guest_node.clone(), version: Vec::new() },
    );
    let doc_bytes = hello_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { to: Some(n), bytes, .. }) if n == guest_node => Some(bytes),
            _ => None,
        })
        .expect("owner answers initial DocHello");
    let snap_fx = sync::on_net(
        &mut guest,
        net::In::DocUpdate { board: board_id.into(), node: owner_node.into(), bytes: doc_bytes },
    );
    if let Some(ver) = snap_fx.into_iter().find_map(|e| match e {
        Effect::Net(net::Out::Join { version, .. }) if !version.is_empty() => Some(version),
        _ => None,
    }) {
        let _ = sync::on_net(owner, net::In::DocHello { board: board_id.into(), node: guest_node, version: ver });
    }
    (guest, dev)
}

/// Deliver `Out::Doc` and `Out::Join` (as `DocHello` on version change, matching `ref-sync`) across an
/// undirected graph specified by `edges`. Returns every `(from_index, to_node_id)` doc delivery.
fn deliver_graph(
    peers: &mut [(&mut Core, String)],
    edges: &[(usize, usize)],
    initial: Vec<(usize, Vec<Effect>)>,
) -> Vec<(usize, String)> {
    let mut last_join: Vec<Vec<u8>> = peers
        .iter()
        .map(|(c, _)| c.board().map(|b| b.version()).unwrap_or_default())
        .collect();
    let mut queue: std::collections::VecDeque<(usize, Effect)> = std::collections::VecDeque::new();
    for (from, fx) in initial {
        for e in fx {
            queue.push_back((from, e));
        }
    }
    let mut doc_deliveries = Vec::new();
    let mut steps = 0usize;
    while let Some((from, effect)) = queue.pop_front() {
        steps += 1;
        assert!(steps < 512, "sync message loop did not terminate");
        let sender_node = peers[from].1.clone();
        let neighbors: Vec<usize> = edges
            .iter()
            .filter_map(|&(a, b)| if a == from { Some(b) } else if b == from { Some(a) } else { None })
            .collect();
        match effect {
            Effect::Net(net::Out::Doc { board, to, bytes }) => {
                for idx in neighbors {
                    if to.as_deref().is_none_or(|t| t == peers[idx].1) {
                        doc_deliveries.push((from, peers[idx].1.clone()));
                        let reply = sync::on_net(
                            peers[idx].0,
                            net::In::DocUpdate { board: board.clone(), node: sender_node.clone(), bytes: bytes.clone() },
                        );
                        for e in reply {
                            queue.push_back((idx, e));
                        }
                    }
                }
            }
            Effect::Net(net::Out::Join { board, version, peers: dial }) if !version.is_empty() && dial.is_empty() => {
                if last_join[from] == version {
                    continue;
                }
                last_join[from] = version.clone();
                for idx in neighbors {
                    let reply = sync::on_net(
                        peers[idx].0,
                        net::In::DocHello { board: board.clone(), node: sender_node.clone(), version: version.clone() },
                    );
                    for e in reply {
                        queue.push_back((idx, e));
                    }
                }
            }
            _ => {}
        }
    }
    doc_deliveries
}

/// Deliver `Out::Doc` and `Out::Join` across a star topology rooted at index 0.
fn deliver_star(peers: &mut [(&mut Core, String)], initial: Vec<(usize, Vec<Effect>)>) -> Vec<(usize, String)> {
    let edges: Vec<(usize, usize)> = (1..peers.len()).map(|i| (0, i)).collect();
    deliver_graph(peers, &edges, initial)
}

fn sign_access_record(dev: &FakeDevice, mut body: access::AccessBody) -> access::SignedAccess {
    body.signer = dev.node_id();
    let mut msg = b"miref-board-access-v1\0".to_vec();
    msg.extend(serde_json::to_vec(&body).unwrap());
    let signature = dev.sign(&msg);
    access::SignedAccess { body, signature }
}

fn write_owner_pin(store: &MemStore, dev: &FakeDevice, board: &str, owner_node: &str) {
    let mut msg = b"miref-owner-pin-v1\0".to_vec();
    msg.extend(board.as_bytes());
    msg.push(0);
    msg.extend(owner_node.as_bytes());
    let pin = serde_json::json!({
        "board": board,
        "ownerNode": owner_node,
        "signature": dev.sign(&msg),
    });
    store.write(&format!("access/{board}.pin.json"), &serde_json::to_vec(&pin).unwrap()).unwrap();
}

fn connect_pair(a: &mut Core, a_node: &str, b: &mut Core, b_node: &str, board_id: &str) {
    let _ = sync::on_net(a, net::In::PeerUp { board: board_id.into(), node: b_node.into(), user: net::PeerUser::default() });
    let _ = sync::on_net(b, net::In::PeerUp { board: board_id.into(), node: a_node.into(), user: net::PeerUser::default() });
    let a_ver = a.board().map(|d| d.version()).unwrap_or_default();
    let b_ver = b.board().map(|d| d.version()).unwrap_or_default();
    let _ = sync::on_net(a, net::In::DocHello { board: board_id.into(), node: b_node.into(), version: b_ver });
    let _ = sync::on_net(b, net::In::DocHello { board: board_id.into(), node: a_node.into(), version: a_ver });
}

#[test]
fn guest_edits_fan_out_to_other_editors_and_viewers_and_confirm_unsent() {
    let (mut owner, _os, owner_dev, mut g1, _gs1, g1_dev, board_id, edit_link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let g1_node = g1_dev.node_id();

    // Complete initial DocHello handshake for g1 (setup_owner_and_guest only sent g1 -> owner).
    let init_ver = owner.board().unwrap().version();
    let _ = sync::on_net(&mut g1, net::In::DocHello { board: board_id.clone(), node: owner_node.clone(), version: init_ver.clone() });
    let _ = sync::on_net(&mut owner, net::In::DocHello { board: board_id.clone(), node: g1_node.clone(), version: init_ver.clone() });

    // Join a second editor guest (g2) and a viewer guest (viewer).
    let (mut g2, g2_dev) = join_guest_to_owner(
        &mut owner, &owner_node, &board_id, &edit_link, 33, 3, "Guest2", Capabilities::web_editor(),
    );
    let g2_node = g2_dev.node_id();

    let view_link = access::create_link(&mut owner, &board_id, access::Role::Viewer, false)
        .unwrap()
        .into_iter()
        .find_map(|e| match e { Effect::Copy(u) => Some(u), _ => None })
        .unwrap();
    let (mut viewer, viewer_dev) = join_guest_to_owner(
        &mut owner, &owner_node, &board_id, &view_link, 44, 4, "Viewer", Capabilities::viewer(),
    );
    let viewer_node = viewer_dev.node_id();

    let has_text = |core: &Core, text: &str| {
        core.board().unwrap().items().iter().any(|i| i.text == text)
    };

    // 1. Guest 1 adds a note -> must reach owner, guest 2, and viewer; all versions equal; unsent clears.
    let _ = g1.dispatch(Event::Paste("from guest 1".into()), &g1.ui_state(false, false));
    assert!(g1.unsent_changes());
    let g1_fx = g1.flush();

    deliver_star(
        &mut [
            (&mut owner, owner_node.clone()),
            (&mut g1, g1_node.clone()),
            (&mut g2, g2_node.clone()),
            (&mut viewer, viewer_node.clone()),
        ],
        vec![(1, g1_fx)],
    );

    assert!(has_text(&owner, "from guest 1"), "owner missing g1 note");
    assert!(has_text(&g2, "from guest 1"), "g2 missing g1 note");
    assert!(has_text(&viewer, "from guest 1"), "viewer missing g1 note");
    let v_after_g1 = owner.board().unwrap().version();
    assert!(sync::same_version(&v_after_g1, &g1.board().unwrap().version()));
    assert!(sync::same_version(&v_after_g1, &g2.board().unwrap().version()));
    assert!(sync::same_version(&v_after_g1, &viewer.board().unwrap().version()));
    assert!(!g1.unsent_changes(), "g1 unsent_changes must clear after owner confirms");
    assert!(!g2.unsent_changes(), "g2 must not report unsent changes");

    // 2. Guest 2 adds a note -> must reach owner, guest 1, and viewer; all versions equal; unsent clears.
    let _ = g2.dispatch(Event::Paste("from guest 2".into()), &g2.ui_state(false, false));
    assert!(g2.unsent_changes());
    let g2_fx = g2.flush();

    deliver_star(
        &mut [
            (&mut owner, owner_node.clone()),
            (&mut g1, g1_node.clone()),
            (&mut g2, g2_node.clone()),
            (&mut viewer, viewer_node.clone()),
        ],
        vec![(2, g2_fx)],
    );

    assert!(has_text(&owner, "from guest 2"), "owner missing g2 note");
    assert!(has_text(&g1, "from guest 2"), "g1 missing g2 note");
    assert!(has_text(&viewer, "from guest 2"), "viewer missing g2 note");
    let v_after_g2 = owner.board().unwrap().version();
    assert!(sync::same_version(&v_after_g2, &g1.board().unwrap().version()));
    assert!(sync::same_version(&v_after_g2, &g2.board().unwrap().version()));
    assert!(sync::same_version(&v_after_g2, &viewer.board().unwrap().version()));
    assert!(!g1.unsent_changes());
    assert!(!g2.unsent_changes(), "g2 unsent_changes must clear after owner confirms");

    // 3. Concurrent edits by g1 and g2 -> all four converge and unsent clears on both guests.
    let _ = g1.dispatch(Event::Paste("concurrent 1".into()), &g1.ui_state(false, false));
    let _ = g2.dispatch(Event::Paste("concurrent 2".into()), &g2.ui_state(false, false));
    let fx_c1 = g1.flush();
    let fx_c2 = g2.flush();

    deliver_star(
        &mut [
            (&mut owner, owner_node.clone()),
            (&mut g1, g1_node.clone()),
            (&mut g2, g2_node.clone()),
            (&mut viewer, viewer_node.clone()),
        ],
        vec![(1, fx_c1), (2, fx_c2)],
    );

    let v_conc = owner.board().unwrap().version();
    for (label, c) in [("owner", &owner), ("g1", &g1), ("g2", &g2), ("viewer", &viewer)] {
        assert!(sync::same_version(&v_conc, &c.board().unwrap().version()), "{label} version diverged");
        assert!(has_text(c, "concurrent 1"), "{label} missing concurrent 1");
        assert!(has_text(c, "concurrent 2"), "{label} missing concurrent 2");
    }
    assert!(!g1.unsent_changes(), "g1 unsent must clear after concurrent sync");
    assert!(!g2.unsent_changes(), "g2 unsent must clear after concurrent sync");

    // 4. Removed guest must not receive forwarded updates even before PeerDown arrives.
    let _ = access::remove_guest(&mut owner, &board_id, &g2_node).unwrap();
    let _ = g1.dispatch(Event::Paste("secret".into()), &g1.ui_state(false, false));
    let fx_after_rm = g1.flush();

    let delivered = deliver_star(
        &mut [
            (&mut owner, owner_node.clone()),
            (&mut g1, g1_node.clone()),
            (&mut g2, g2_node.clone()),
            (&mut viewer, viewer_node.clone()),
        ],
        vec![(1, fx_after_rm)],
    );
    assert!(
        !delivered.iter().any(|(from, to)| *from == 0 && to == &g2_node),
        "owner must not forward doc updates to a removed guest: {delivered:?}"
    );
    assert!(has_text(&owner, "secret"));
    assert!(has_text(&viewer, "secret"));
    assert!(!has_text(&g2, "secret"));
}

#[test]
fn reopened_guest_board_from_library_dials_owner_and_syncs_missed_edits() {
    let (mut owner, _os, owner_dev, guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::all());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    // Persist a custom relay URL in the guest's studio-sync.json, matching a real relay join.
    let mut cfg = sync::config(&guest, &board_id);
    cfg.lan = true;
    cfg.relay_url = "https://relay.miref.e18.us:8443/".into();
    sync::set_config(&guest, &board_id, &cfg).unwrap();

    // Guest quits; owner sees PeerDown and adds a note while guest is offline.
    drop(guest);
    let _ = sync::on_net(&mut owner, net::In::PeerDown { board: board_id.clone(), node: guest_node.clone() });
    let _ = owner.dispatch(Event::Paste("note while guest offline".into()), &owner.ui_state(false, false));
    let _ = owner.flush();

    // Fresh Core restarts on the guest's saved store (no Google sign-in, no link), opens board from library.
    let mut reopened = make_core(guest_store, guest_dev, 20, Capabilities::all());
    let open_fx = reopened.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    assert!(!open_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{open_fx:?}");
    assert_eq!(reopened.board_id(), Some(board_id.as_str()));

    let tick_fx = reopened.dispatch(Event::Tick, &Default::default());
    assert!(
        tick_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == "https://relay.miref.e18.us:8443/"
        )),
        "reopened guest must start transport on the board's saved relay: {tick_fx:?}"
    );
    let join_peers = tick_fx
        .iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Join { board, peers, .. }) if board == &board_id => Some(peers.clone()),
            _ => None,
        })
        .expect("reopened guest must emit Out::Join on tick");
    assert!(
        join_peers.contains(&owner_node),
        "reopened guest Join must dial the owner from its saved access record, got {join_peers:?}"
    );

    // Once the transport connects to the owner and exchanges DocHello, the guest receives the offline edit.
    let guest_ver = reopened.board().unwrap().version();
    let _ = sync::on_net(&mut reopened, net::In::Started { board: board_id.clone(), node: guest_node.clone(), ticket: guest_node.clone() });
    let _ = sync::on_net(&mut owner, net::In::PeerUp { board: board_id.clone(), node: guest_node.clone(), user: net::PeerUser::default() });
    let _ = sync::on_net(&mut reopened, net::In::PeerUp { board: board_id.clone(), node: owner_node.clone(), user: net::PeerUser::default() });
    let owner_hello = sync::on_net(&mut owner, net::In::DocHello { board: board_id.clone(), node: guest_node, version: guest_ver });
    let diff = owner_hello
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("owner sends missed updates to reconnected guest");
    let _ = sync::on_net(&mut reopened, net::In::DocUpdate { board: board_id, node: owner_node, bytes: diff });
    assert!(
        reopened.board().unwrap().items().iter().any(|i| i.text == "note while guest offline"),
        "reopened guest must receive edits made while it was offline"
    );
}

#[test]
fn removed_guest_reopen_gets_removal_record_and_never_reconnects_after() {
    let (mut owner, _os, owner_dev, guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::all());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();

    // Guest quits; while offline, owner removes the guest.
    drop(guest);
    let _ = sync::on_net(&mut owner, net::In::PeerDown { board: board_id.clone(), node: guest_node.clone() });
    let _ = access::remove_guest(&mut owner, &board_id, &guest_node).unwrap();

    // First reopen: guest still holds its stale record, so it dials owner, gets the removal record on PeerSeen,
    // leaves the session, closes the board, and turns off auto-host (`lan = false`).
    let mut reopened = make_core(guest_store.clone(), guest_dev.clone(), 21, Capabilities::all());
    let _ = reopened.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let tick_fx = reopened.dispatch(Event::Tick, &Default::default());
    assert!(tick_fx.iter().any(|e| matches!(
        e,
        Effect::Net(net::Out::Join { board, peers, .. }) if board == &board_id && peers.contains(&owner_node)
    )));

    let seen_fx = sync::on_net(&mut owner, net::In::PeerSeen { board: board_id.clone(), node: guest_node });
    assert!(!seen_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))));
    let rm_bytes = seen_fx
        .into_iter()
        .find_map(|e| match e {
            Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes),
            _ => None,
        })
        .expect("owner sends removal record on PeerSeen");
    let rm_fx = reopened.dispatch(
        Event::Net(net::In::Access { board: board_id.clone(), node: owner_node, bytes: rm_bytes }),
        &Default::default(),
    );
    assert!(rm_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Leave { board }) if board == &board_id)));
    assert!(reopened.board().is_none(), "removed guest board must close");
    assert!(!sync::config(&reopened, &board_id).lan);

    // Next reopen on the updated store: guest has the removal record on disk and must never dial or start sync.
    let mut later = make_core(guest_store, guest_dev, 22, Capabilities::all());
    let _ = later.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let later_tick = later.dispatch(Event::Tick, &Default::default());
    assert!(
        !later_tick.iter().any(|e| matches!(e, Effect::Net(net::Out::Start { .. } | net::Out::Join { .. }))),
        "already-removed guest must not reconnect on tick: {later_tick:?}"
    );
    let manual = sync::host(&mut later, &board_id);
    assert!(
        manual.iter().any(|e| matches!(e, Effect::Error(_)))
            && !manual.iter().any(|e| matches!(e, Effect::Net(net::Out::Join { .. }))),
        "removed guest must not host or dial manually: {manual:?}"
    );
}

#[test]
fn mesh_guest_to_guest_direct_link_avoids_amplification_and_duplicate_snapshot_writes() {
    let (mut owner, owner_store, owner_dev, mut g1, _gs1, g1_dev, board_id, edit_link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let g1_node = g1_dev.node_id();
    let init_ver = owner.board().unwrap().version();
    let _ = sync::on_net(&mut g1, net::In::DocHello { board: board_id.clone(), node: owner_node.clone(), version: init_ver.clone() });
    let _ = sync::on_net(&mut owner, net::In::DocHello { board: board_id.clone(), node: g1_node.clone(), version: init_ver.clone() });

    // Join g2 (editor) and viewer, keeping their stores so we can count `doc.loro` writes.
    let g2_store = MemStore::default();
    let g2_dev = FakeDevice::new(33, "Guest2");
    let g2_node = g2_dev.node_id();
    let mut g2 = make_core(g2_store.clone(), g2_dev.clone(), 3, Capabilities::web_editor());
    let _ = sync::open_link(&mut g2, &edit_link);
    let _ = sync::on_net(&mut g2, net::In::Started { board: board_id.clone(), node: g2_node.clone(), ticket: g2_node.clone() });
    let join_bytes = sync::on_net(&mut g2, net::In::PeerSeen { board: board_id.clone(), node: owner_node.clone() })
        .into_iter()
        .find_map(|e| match e { Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes), _ => None })
        .unwrap();
    let admit_fx = sync::on_net(&mut owner, net::In::Access { board: board_id.clone(), node: g2_node.clone(), bytes: join_bytes });
    let rec_for_g2 = admit_fx.iter().find_map(|e| match e {
        Effect::Net(net::Out::Access { node, bytes, .. }) if node == &g2_node => Some(bytes.clone()),
        _ => None,
    }).unwrap();
    let rec_for_g1 = admit_fx.iter().find_map(|e| match e {
        Effect::Net(net::Out::Access { node, bytes, .. }) if node == &g1_node => Some(bytes.clone()),
        _ => None,
    }).unwrap();
    let _ = sync::on_net(&mut g2, net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_for_g2 });
    let _ = sync::on_net(&mut g1, net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_for_g1 });
    let _ = sync::on_net(&mut owner, net::In::PeerUp { board: board_id.clone(), node: g2_node.clone(), user: net::PeerUser::default() });
    let _ = sync::on_net(&mut g2, net::In::PeerUp { board: board_id.clone(), node: owner_node.clone(), user: net::PeerUser::default() });
    let snap = sync::on_net(&mut owner, net::In::DocHello { board: board_id.clone(), node: g2_node.clone(), version: Vec::new() })
        .into_iter()
        .find_map(|e| match e { Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes), _ => None })
        .unwrap();
    let _ = sync::on_net(&mut g2, net::In::DocUpdate { board: board_id.clone(), node: owner_node.clone(), bytes: snap });
    connect_pair(&mut owner, &owner_node, &mut g2, &g2_node, &board_id);

    // Direct guest-to-guest link (full mesh: 0-1, 0-2, 1-2).
    connect_pair(&mut g1, &g1_node, &mut g2, &g2_node, &board_id);

    let doc_path = format!("boards/{board_id}/doc.loro");
    let owner_writes_before = owner_store.write_count(&doc_path);
    let g2_writes_before = g2_store.write_count(&doc_path);

    // G1 edits and flushes; in a mesh, G1's broadcast hits both owner and G2 directly,
    // AND owner may forward to G2 before G2's DocHello reaches owner.
    let _ = g1.dispatch(Event::Paste("mesh note".into()), &g1.ui_state(false, false));
    let g1_fx = g1.flush();

    let mesh_edges = [(0, 1), (0, 2), (1, 2)];
    let deliveries = deliver_graph(
        &mut [(&mut owner, owner_node.clone()), (&mut g1, g1_node.clone()), (&mut g2, g2_node.clone())],
        &mesh_edges,
        vec![(1, g1_fx)],
    );

    // G2 must NEVER forward any Doc back to owner or G1.
    assert!(
        !deliveries.iter().any(|(from, _)| *from == 2),
        "guest g2 must never forward doc updates in a mesh: {deliveries:?}"
    );
    // All three converge.
    let v = owner.board().unwrap().version();
    assert!(sync::same_version(&v, &g1.board().unwrap().version()));
    assert!(sync::same_version(&v, &g2.board().unwrap().version()));
    assert!(g2.board().unwrap().items().iter().any(|i| i.text == "mesh note"));

    // Every receiver persisted the snapshot AT MOST ONCE (duplicate import returned early).
    assert_eq!(owner_store.write_count(&doc_path) - owner_writes_before, 1);
    assert_eq!(g2_store.write_count(&doc_path) - g2_writes_before, 1);

    // Explicitly re-delivering the same bytes as a duplicate produces no Items/Doc/snapshot write.
    let dup_bytes = owner.board().unwrap().updates_since(&init_ver).unwrap();
    let dup_fx = sync::on_net(&mut g2, net::In::DocUpdate { board: board_id.clone(), node: owner_node, bytes: dup_bytes });
    assert!(!dup_fx.iter().any(|e| matches!(e, Effect::Items { .. } | Effect::Net(net::Out::Doc { .. }))), "{dup_fx:?}");
    assert_eq!(g2_store.write_count(&doc_path) - g2_writes_before, 1, "duplicate import must not rewrite doc.loro");
}

#[test]
fn two_owner_devices_sync_with_guests_without_echo_loops_or_duplicate_writes() {
    let (mut d1, d1_store, d1_dev, mut g1, g1_store, g1_dev, board_id, edit_link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::all());
    let d1_node = d1_dev.node_id();
    let g1_node = g1_dev.node_id();

    // Admit g2 as a second editor guest on d1.
    let g2_store = MemStore::default();
    let g2_dev = FakeDevice::new(33, "Guest2");
    let g2_node = g2_dev.node_id();
    let mut g2 = make_core(g2_store.clone(), g2_dev.clone(), 3, Capabilities::web_editor());
    let _ = sync::open_link(&mut g2, &edit_link);
    let _ = sync::on_net(&mut g2, net::In::Started { board: board_id.clone(), node: g2_node.clone(), ticket: g2_node.clone() });
    let join_bytes = sync::on_net(&mut g2, net::In::PeerSeen { board: board_id.clone(), node: d1_node.clone() })
        .into_iter()
        .find_map(|e| match e { Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes), _ => None })
        .unwrap();
    let admit_fx = sync::on_net(&mut d1, net::In::Access { board: board_id.clone(), node: g2_node.clone(), bytes: join_bytes });
    let rec_for_g2 = admit_fx.iter().find_map(|e| match e {
        Effect::Net(net::Out::Access { node, bytes, .. }) if node == &g2_node => Some(bytes.clone()),
        _ => None,
    }).unwrap();
    let rec_for_g1 = admit_fx.iter().find_map(|e| match e {
        Effect::Net(net::Out::Access { node, bytes, .. }) if node == &g1_node => Some(bytes.clone()),
        _ => None,
    }).unwrap();
    let _ = sync::on_net(&mut g2, net::In::Access { board: board_id.clone(), node: d1_node.clone(), bytes: rec_for_g2 });
    let _ = sync::on_net(&mut g1, net::In::Access { board: board_id.clone(), node: d1_node.clone(), bytes: rec_for_g1 });

    // Create a second owner device D2 and add it to the Owner member's device list (rev + 1).
    let d2_store = MemStore::default();
    let d2_dev = FakeDevice::new(55, "OwnerLaptop");
    let d2_node = d2_dev.node_id();

    let mut rec: access::SignedAccess =
        serde_json::from_slice(&d1_store.read(&format!("access/{board_id}.json")).unwrap()).unwrap();
    rec.body.rev += 1;
    rec.body.members[0].nodes.push(d2_node.clone());
    let signed_rev = sign_access_record(&d1_dev, rec.body);
    let rec_json = serde_json::to_vec(&signed_rev).unwrap();
    let rec_msg = serde_json::to_vec(&serde_json::json!({ "record": signed_rev })).unwrap();

    // Update D1, G1, G2 with the new record, and seed D2's store with the record, pin, and board snapshot.
    d1_store.write(&format!("access/{board_id}.json"), &rec_json).unwrap();
    let _ = sync::on_net(&mut g1, net::In::Access { board: board_id.clone(), node: d1_node.clone(), bytes: rec_msg.clone() });
    let _ = sync::on_net(&mut g2, net::In::Access { board: board_id.clone(), node: d1_node.clone(), bytes: rec_msg });
    // Reload D1's cached access record by dispatching the same record (or saving directly via a fresh Core).
    let mut d1 = make_core(d1_store.clone(), d1_dev.clone(), 10, Capabilities::all());
    let _ = d1.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let d1_host_fx = sync::host(&mut d1, &board_id);
    let _ = sync::on_net(&mut d1, net::In::Started { board: board_id.clone(), node: d1_node.clone(), ticket: d1_node.clone() });

    let snap = d1.board().unwrap().snapshot().unwrap();
    d2_store.write(&format!("boards/{board_id}/doc.loro"), &snap).unwrap();
    d2_store.write(&format!("boards/{board_id}/board.json"), &d1_store.read(&format!("boards/{board_id}/board.json")).unwrap()).unwrap();
    d2_store.write(&format!("access/{board_id}.json"), &rec_json).unwrap();
    write_owner_pin(&d2_store, &d2_dev, &board_id, &d1_node);

    let mut d2 = make_core(d2_store.clone(), d2_dev.clone(), 11, Capabilities::all());
    let _ = d2.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let d2_host_fx = sync::host(&mut d2, &board_id);
    let _ = sync::on_net(&mut d2, net::In::Started { board: board_id.clone(), node: d2_node.clone(), ticket: d2_node.clone() });

    // Check dial_peers (Blocking #1): owner devices dial ONLY each other, never guests;
    // guests dial ONLY member/owner devices, never other guests.
    let d1_join_peers = d1_host_fx.iter().find_map(|e| match e {
        Effect::Net(net::Out::Join { board, peers, .. }) if board == &board_id => Some(peers.clone()),
        _ => None,
    }).unwrap();
    let d2_join_peers = d2_host_fx.iter().find_map(|e| match e {
        Effect::Net(net::Out::Join { board, peers, .. }) if board == &board_id => Some(peers.clone()),
        _ => None,
    }).unwrap();
    assert_eq!(d1_join_peers, vec![d2_node.clone()], "D1 must dial only D2, never guests");
    assert_eq!(d2_join_peers, vec![d1_node.clone()], "D2 must dial only D1, never guests");

    // Reopen g1 on a fresh Core to check its dial_peers too.
    let mut g1_reopen = make_core(g1_store.clone(), g1_dev.clone(), 12, Capabilities::all());
    let _ = g1_reopen.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let g1_join_peers = sync::host(&mut g1_reopen, &board_id).into_iter().find_map(|e| match e {
        Effect::Net(net::Out::Join { board, peers, .. }) if board == board_id => Some(peers),
        _ => None,
    }).unwrap();
    assert!(g1_join_peers.contains(&d1_node) && g1_join_peers.contains(&d2_node));
    assert!(!g1_join_peers.contains(&g2_node), "guest must never dial another guest");

    // Ensure g2 has the initial board snapshot too.
    let _ = sync::on_net(&mut g2, net::In::DocUpdate { board: board_id.clone(), node: d1_node.clone(), bytes: snap });

    // 1. Bridge topology: G1 -- D1 -- D2 -- G2.
    //    G1's edit must cross D1 -> D2 -> G2 and converge on all 4 devices.
    connect_pair(&mut g1, &g1_node, &mut d1, &d1_node, &board_id);
    connect_pair(&mut d1, &d1_node, &mut d2, &d2_node, &board_id);
    connect_pair(&mut d2, &d2_node, &mut g2, &g2_node, &board_id);

    let doc_path = format!("boards/{board_id}/doc.loro");
    let (d1_w0, d2_w0, g2_w0) = (
        d1_store.write_count(&doc_path),
        d2_store.write_count(&doc_path),
        g2_store.write_count(&doc_path),
    );
    let _ = g1.dispatch(Event::Paste("across two owners".into()), &g1.ui_state(false, false));
    let fx = g1.flush();
    let bridge_edges = [(0, 1), (0, 2), (1, 3)]; // 0=D1, 1=D2, 2=G1, 3=G2
    deliver_graph(
        &mut [
            (&mut d1, d1_node.clone()),
            (&mut d2, d2_node.clone()),
            (&mut g1, g1_node.clone()),
            (&mut g2, g2_node.clone()),
        ],
        &bridge_edges,
        vec![(2, fx)],
    );
    let v_bridge = d1.board().unwrap().version();
    for (label, c) in [("d1", &d1), ("d2", &d2), ("g1", &g1), ("g2", &g2)] {
        assert!(sync::same_version(&v_bridge, &c.board().unwrap().version()), "{label} diverged");
        assert!(c.board().unwrap().items().iter().any(|i| i.text == "across two owners"), "{label} missing note");
    }
    assert_eq!(d1_store.write_count(&doc_path) - d1_w0, 1);
    assert_eq!(d2_store.write_count(&doc_path) - d2_w0, 1);
    assert_eq!(g2_store.write_count(&doc_path) - g2_w0, 1);

    // 2. Shared-guest diamond: both G1 and G2 connect to BOTH D1 and D2 (and D1 -- D2).
    //    G1 edits -> both D1 and D2 receive directly and cross-forward; duplicate imports must
    //    terminate immediately and write `doc.loro` at most once per receiving device.
    connect_pair(&mut g1, &g1_node, &mut d2, &d2_node, &board_id);
    connect_pair(&mut g2, &g2_node, &mut d1, &d1_node, &board_id);
    let (d1_w1, d2_w1, g2_w1) = (
        d1_store.write_count(&doc_path),
        d2_store.write_count(&doc_path),
        g2_store.write_count(&doc_path),
    );
    let _ = g1.dispatch(Event::Paste("diamond edit".into()), &g1.ui_state(false, false));
    let fx2 = g1.flush();
    let diamond_edges = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3)];
    let deliveries = deliver_graph(
        &mut [
            (&mut d1, d1_node),
            (&mut d2, d2_node),
            (&mut g1, g1_node),
            (&mut g2, g2_node),
        ],
        &diamond_edges,
        vec![(2, fx2)],
    );
    assert!(!deliveries.iter().any(|(from, _)| *from == 3), "g2 must never forward");
    let v_diamond = d1.board().unwrap().version();
    for (label, c) in [("d1", &d1), ("d2", &d2), ("g1", &g1), ("g2", &g2)] {
        assert!(sync::same_version(&v_diamond, &c.board().unwrap().version()), "{label} diverged in diamond");
        assert!(c.board().unwrap().items().iter().any(|i| i.text == "diamond edit"), "{label} missing diamond note");
    }
    assert_eq!(d1_store.write_count(&doc_path) - d1_w1, 1, "D1 wrote snapshot more than once");
    assert_eq!(d2_store.write_count(&doc_path) - d2_w1, 1, "D2 wrote snapshot more than once");
    assert_eq!(g2_store.write_count(&doc_path) - g2_w1, 1, "G2 wrote snapshot more than once");
    assert!(!g1.unsent_changes());
}

#[test]
fn viewer_and_guest_never_forward_and_inactive_first_receipt_never_forwards() {
    let (mut owner, owner_store, owner_dev, mut g1, _gs1, g1_dev, board_id, edit_link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::web_editor());
    let owner_node = owner_dev.node_id();
    let g1_node = g1_dev.node_id();
    let init_ver = owner.board().unwrap().version();
    let _ = sync::on_net(&mut g1, net::In::DocHello { board: board_id.clone(), node: owner_node.clone(), version: init_ver.clone() });
    let _ = sync::on_net(&mut owner, net::In::DocHello { board: board_id.clone(), node: g1_node.clone(), version: init_ver.clone() });

    // Admit g2 (editor guest) and guest_viewer (viewer guest).
    let (mut g2, g2_dev) = join_guest_to_owner(
        &mut owner, &owner_node, &board_id, &edit_link, 33, 3, "Guest2", Capabilities::web_editor(),
    );
    let g2_node = g2_dev.node_id();
    // Propagate updated access record (including g2) to g1.
    let latest_rec: access::SignedAccess =
        serde_json::from_slice(&owner_store.read(&format!("access/{board_id}.json")).unwrap()).unwrap();
    let rec_msg = serde_json::to_vec(&serde_json::json!({ "record": latest_rec })).unwrap();
    let _ = sync::on_net(&mut g1, net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_msg });

    let view_link = access::create_link(&mut owner, &board_id, access::Role::Viewer, false)
        .unwrap()
        .into_iter()
        .find_map(|e| match e { Effect::Copy(u) => Some(u), _ => None })
        .unwrap();
    let (mut guest_viewer, viewer_dev) = join_guest_to_owner(
        &mut owner, &owner_node, &board_id, &view_link, 44, 4, "Viewer", Capabilities::viewer(),
    );
    let viewer_node = viewer_dev.node_id();

    // Add a verified Viewer member and a second Owner device (for the inactive !had_local test).
    let member_viewer_store = MemStore::default();
    let member_viewer_dev = FakeDevice::new(66, "MemberViewer");
    let member_viewer_node = member_viewer_dev.node_id();
    let owner2_store = MemStore::default();
    let owner2_dev = FakeDevice::new(77, "Owner2");
    let owner2_node = owner2_dev.node_id();

    let mut rec: access::SignedAccess =
        serde_json::from_slice(&owner_store.read(&format!("access/{board_id}.json")).unwrap()).unwrap();
    rec.body.rev += 1;
    rec.body.members[0].nodes.push(owner2_node.clone());
    rec.body.members.push(access::Member {
        email: "viewer@example.com".into(),
        name: "Member Viewer".into(),
        role: access::Role::Viewer,
        nodes: vec![member_viewer_node.clone()],
        picture: String::new(),
        expires_ms: None,
        sub: String::new(),
    });
    let signed_rec = sign_access_record(&owner_dev, rec.body);
    let rec_json = serde_json::to_vec(&signed_rec).unwrap();
    let rec_msg = serde_json::to_vec(&serde_json::json!({ "record": signed_rec })).unwrap();
    let _ = sync::on_net(&mut g1, net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_msg.clone() });
    let _ = sync::on_net(&mut g2, net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_msg.clone() });
    let _ = sync::on_net(&mut guest_viewer, net::In::Access { board: board_id.clone(), node: owner_node.clone(), bytes: rec_msg });

    // Seed member_viewer with the board and access record.
    let snap = owner.board().unwrap().snapshot().unwrap();
    member_viewer_store.write(&format!("boards/{board_id}/doc.loro"), &snap).unwrap();
    member_viewer_store.write(&format!("boards/{board_id}/board.json"), &owner_store.read(&format!("boards/{board_id}/board.json")).unwrap()).unwrap();
    member_viewer_store.write(&format!("access/{board_id}.json"), &rec_json).unwrap();
    write_owner_pin(&member_viewer_store, &member_viewer_dev, &board_id, &owner_node);
    let mut member_viewer = make_core(member_viewer_store, member_viewer_dev, 6, Capabilities::all());
    let _ = member_viewer.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let _ = sync::host(&mut member_viewer, &board_id);
    let _ = sync::on_net(&mut member_viewer, net::In::Started { board: board_id.clone(), node: member_viewer_node.clone(), ticket: member_viewer_node.clone() });

    // Wire direct peer links to g2 so each device WOULD have an eligible recipient if it forwarded.
    connect_pair(&mut g1, &g1_node, &mut g2, &g2_node, &board_id);
    connect_pair(&mut guest_viewer, &viewer_node, &mut g2, &g2_node, &board_id);
    connect_pair(&mut member_viewer, &member_viewer_node, &mut g2, &g2_node, &board_id);
    connect_pair(&mut owner, &owner_node, &mut member_viewer, &member_viewer_node, &board_id);

    // Owner makes an edit; send the delta to g1 (editor guest), guest_viewer, and member_viewer.
    let pre_ver = owner.board().unwrap().version();
    let _ = owner.dispatch(Event::Paste("from owner".into()), &owner.ui_state(false, false));
    let delta = owner.board().unwrap().updates_since(&pre_ver).unwrap();

    // 1. Editor guest must NOT forward to g2.
    let g1_fx = sync::on_net(&mut g1, net::In::DocUpdate { board: board_id.clone(), node: owner_node.clone(), bytes: delta.clone() });
    assert!(
        !g1_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "editor guest must never forward doc updates: {g1_fx:?}"
    );
    assert!(g1.board().unwrap().items().iter().any(|i| i.text == "from owner"));

    // 2. Guest viewer must NOT forward to g2.
    let gv_fx = sync::on_net(&mut guest_viewer, net::In::DocUpdate { board: board_id.clone(), node: owner_node.clone(), bytes: delta.clone() });
    assert!(
        !gv_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "guest viewer must never forward doc updates: {gv_fx:?}"
    );

    // 3. Verified member viewer must NOT forward to g2.
    let mv_fx = sync::on_net(&mut member_viewer, net::In::DocUpdate { board: board_id.clone(), node: owner_node.clone(), bytes: delta });
    assert!(
        !mv_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "member viewer must never forward doc updates: {mv_fx:?}"
    );

    // 4. Stale-record guest: owner demotes g2 to Viewer, but g1 hasn't received the new record.
    //    g2 sends a local edit directly to g1 -> g1 must NOT relay it to owner.
    let _ = access::set_guest_role(&mut owner, &board_id, &g2_node, access::Role::Viewer).unwrap();
    let g2_pre = g2.board().unwrap().version();
    let _ = g2.dispatch(Event::Paste("stale guest edit".into()), &g2.ui_state(false, false));
    let g2_delta = g2.board().unwrap().updates_since(&g2_pre).unwrap();
    let stale_fx = sync::on_net(&mut g1, net::In::DocUpdate { board: board_id.clone(), node: g2_node.clone(), bytes: g2_delta });
    assert!(
        !stale_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "stale-record guest must never relay doc updates to owner: {stale_fx:?}"
    );

    // 5. Inactive first receipt (`!had_local`, Minor #5): owner2 has no local `doc.loro` for `board_id`,
    //    joins via link with another board open (inactive), and has g2 connected. Receiving the full
    //    snapshot from owner must NOT forward the whole board to g2.
    owner2_store.write(&format!("access/{board_id}.json"), &rec_json).unwrap();
    write_owner_pin(&owner2_store, &owner2_dev, &board_id, &owner_node);
    let mut owner2 = make_core(owner2_store, owner2_dev, 7, Capabilities::all());
    let _ = sync::open_link(&mut owner2, &format!("https://miref.e18.us/b/{board_id}#t={owner_node}"));
    let _ = sync::on_net(&mut owner2, net::In::Started { board: board_id.clone(), node: owner2_node.clone(), ticket: owner2_node.clone() });
    // Open a different local board so `board_id` is inactive while its session stays active.
    let _ = library::create(&mut owner2, "Other", "");
    assert_ne!(owner2.board_id(), Some(board_id.as_str()));
    let _ = sync::on_net(&mut owner2, net::In::PeerUp { board: board_id.clone(), node: g2_node.clone(), user: net::PeerUser::default() });
    let _ = sync::on_net(&mut owner2, net::In::DocHello { board: board_id.clone(), node: g2_node, version: g2_pre });
    let full_snap = owner.board().unwrap().snapshot().unwrap();
    let first_rx_fx = sync::on_net(&mut owner2, net::In::DocUpdate { board: board_id, node: owner_node, bytes: full_snap });
    assert!(
        !first_rx_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))),
        "inactive first receipt (!had_local) must not forward the whole board: {first_rx_fx:?}"
    );
}

#[test]
fn dial_peers_excludes_guests_so_offline_owner_bounds_dial_targets() {
    let (owner, owner_store, owner_dev, guest, guest_store, guest_dev, board_id, _link) =
        setup_owner_and_guest(access::Role::Editor, Capabilities::all());
    let owner_node = owner_dev.node_id();
    let guest_node = guest_dev.node_id();
    drop(owner);
    drop(guest);

    // Seed an authentic access record containing 30 guests alongside the single owner.
    let mut rec: access::SignedAccess =
        serde_json::from_slice(&owner_store.read(&format!("access/{board_id}.json")).unwrap()).unwrap();
    rec.body.rev += 1;
    for i in 0..29u8 {
        let extra = FakeDevice::new(100 + i, "OldGuest");
        rec.body.guests.push(access::Guest {
            node: extra.node_id(),
            name: format!("Old Guest {i}"),
            role: access::Role::Editor,
            link: "l1".into(),
            expires_ms: None,
        });
    }
    assert_eq!(rec.body.guests.len(), 30);
    let signed = sign_access_record(&owner_dev, rec.body);
    let rec_json = serde_json::to_vec(&signed).unwrap();
    owner_store.write(&format!("access/{board_id}.json"), &rec_json).unwrap();
    guest_store.write(&format!("access/{board_id}.json"), &rec_json).unwrap();

    // 1. Single-device owner reopens: dials 0 peers (never dials any of the 30 guests).
    let mut reopened_owner = make_core(owner_store, owner_dev, 30, Capabilities::all());
    let _ = reopened_owner.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let owner_tick = reopened_owner.dispatch(Event::Tick, &Default::default());
    let owner_join_peers = owner_tick.iter().find_map(|e| match e {
        Effect::Net(net::Out::Join { board, peers, .. }) if board == &board_id => Some(peers.clone()),
        _ => None,
    }).expect("owner emits Join on reopen");
    assert!(owner_join_peers.is_empty(), "owner must not dial any of the 30 guests: {owner_join_peers:?}");

    // 2. Guest reopens while owner is offline: dials ONLY the 1 owner node, never the 29 other guests.
    let mut reopened_guest = make_core(guest_store, guest_dev, 31, Capabilities::all());
    let _ = reopened_guest.dispatch(Event::OpenBoard(board_id.clone()), &Default::default());
    let guest_tick = reopened_guest.dispatch(Event::Tick, &Default::default());
    let guest_join_peers = guest_tick.iter().find_map(|e| match e {
        Effect::Net(net::Out::Join { board, peers, .. }) if board == &board_id => Some(peers.clone()),
        _ => None,
    }).expect("guest emits Join on reopen");
    assert_eq!(guest_join_peers, vec![owner_node], "guest must dial only owner, not the 29 other guests");
    let _ = sync::on_net(&mut reopened_guest, net::In::Started { board: board_id.clone(), node: guest_node.clone(), ticket: guest_node });

    // Subsequent ticks while owner remains offline must NOT re-emit Out::Join (which would reset backoff).
    for _ in 0..10 {
        let fx = reopened_guest.dispatch(Event::Tick, &Default::default());
        assert!(
            !fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Join { .. }))),
            "ticks while owner is offline must not emit Out::Join: {fx:?}"
        );
    }
}
