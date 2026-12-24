use crate::account::{self, Card};
use crate::blob::{self, BLOB_CHUNK, CIPHER_CHUNK, Decryptor, Encryptor, TAG_LEN};
use crate::entry::{self, Entry, KIND_COMMENT_SNAPSHOT, KIND_COMMENT_UPDATE, KIND_SNAPSHOT, KIND_UPDATE, Payload};
use crate::keys;
use crate::record::{self, AccountEntry, Acl, Head, KeeperAddr, LinkEntry, NodeEntry, SignedKeep};
use crate::wire;
use crate::{MAX_ENTRY_BYTES, MAX_PAYLOAD_NAME_CHARS, MAX_SNAPSHOT_BYTES, encode_hex};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};

fn key_from(seed_byte: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed_byte; 32])
}

fn sample_keeper() -> KeeperAddr {
    KeeperAddr {
        node: key_from(0x99).verifying_key().to_bytes(),
        relay: "https://relay.miref.e18.us:8443/".into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_head(
    board: &str,
    founder: &SigningKey,
    signer: &SigningKey,
    signers: Vec<[u8; 32]>,
    owners: Vec<[u8; 32]>,
    rev: u64,
    access_rev: u64,
    epoch: u32,
) -> Head {
    let salt = keys::keep_salt(board);
    let founder_pub = founder.verifying_key().to_bytes();
    Head {
        v: 1,
        keep_id: keys::keep_id(&salt, &founder_pub),
        salt,
        founder: founder_pub,
        rev,
        access_rev,
        epoch,
        signer: signer.verifying_key().to_bytes(),
        signers,
        owners,
        keeper: sample_keeper(),
        acl_hash: [0u8; 32],
        off: false,
        moved: None, deleted: false,
    }
}

fn make_acl(keep_id: &[u8; 16], epoch: u32, bck: &[u8; 32], node_pub: [u8; 32], link_pub: [u8; 32], id_hash: [u8; 16]) -> Acl {
    Acl {
        nodes: vec![NodeEntry {
            key: node_pub,
            write: true,
            comment: false,
            expires_ms: None,
            wrap: keys::seal(&node_pub, keep_id, epoch, bck).unwrap(),
        }],
        links: vec![LinkEntry {
            key: link_pub,
            id_hash,
            write: true,
            comment: false,
            expires_ms: Some(1_800_000_000_000),
            wrap: keys::seal(&link_pub, keep_id, epoch, bck).unwrap(),
        }],
        prev_keys: keys::prev_keys_seal(bck, keep_id, epoch, &[]),
        seal_vv: keys::seal_vv(bck, keep_id, epoch, b"vv-1"),
        account: None,
    }
}

// Test 1: Known answers (pinned hex strings).
#[test]
fn known_answers() {
    let board = "1700000000000-seed-1";
    let link_id = "link-abc";
    let secret = "secret-xyz";
    let founder_pub = key_from(0x11).verifying_key().to_bytes();
    let bck = [0x22u8; 32];
    let file_hash = [0x33u8; 32];

    let salt = keys::keep_salt(board);
    let kid = keys::keep_id(&salt, &founder_pub);
    let lkey = keys::link_key(board, link_id, secret);
    let lpub = lkey.verifying_key().to_bytes();
    let lid_hash = keys::link_id_hash(&salt, link_id);
    let bid = blob::blob_id(&bck, &file_hash);

    assert_eq!(encode_hex(&salt), "b95c9444c06e961fe40e7191f3fa761aff964a3eb42ada0f437515485cbba848");
    assert_eq!(encode_hex(&kid), "4d038246e5c7dde15ec6966788b8b630");
    assert_eq!(encode_hex(&lpub), "38c237988354275c5260cccce1f209d90bd53d8c481fb2b9be1e8bfab6e42bb8");
    assert_eq!(encode_hex(&lid_hash), "33b6dd50192fdbcf19a9135b8b694070");
    assert_eq!(encode_hex(&bid), "7b27f2cf17665e8e22fc0afacf280177");
}

#[test]
fn password_link_id_hash_binds_secret_hash() {
    let salt = keys::keep_salt("board");
    let password_hash = "0123456789abcdef".repeat(4);
    let id_hash = keys::link_id_hash_with_secret(&salt, "link", &password_hash);
    assert_eq!(id_hash, keys::link_id_hash_with_secret(&salt, "link", &password_hash));
    assert_ne!(id_hash, keys::link_id_hash(&salt, "link"));
    assert_ne!(id_hash, keys::link_id_hash_with_secret(&salt, "link", &"0".repeat(64)));
    assert_ne!(id_hash, keys::link_id_hash_with_secret(&salt, "link-2", &password_hash));
    assert_ne!(id_hash, keys::link_id_hash_with_secret(&keys::keep_salt("other"), "link", &password_hash));
}

#[test]
fn acl_v1_json_defaults_comment_and_node_expiry() {
    let kid = [0x55u8; 16];
    let bck = [0x66u8; 32];
    let nkey = key_from(0x31).verifying_key().to_bytes();
    let lkey = key_from(0x32).verifying_key().to_bytes();
    let wrap = keys::seal(&nkey, &kid, 1, &bck).unwrap();
    let lwrap = keys::seal(&lkey, &kid, 1, &bck).unwrap();
    let v1_json = serde_json::json!({
        "nodes": [{
            "key": encode_hex(&nkey),
            "write": false,
            "wrap": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, wrap),
        }],
        "links": [{
            "key": encode_hex(&lkey),
            "idHash": encode_hex(&[0x77u8; 16]),
            "write": false,
            "wrap": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, lwrap),
        }],
        "prevKeys": "",
        "sealVv": "",
    });
    let acl: Acl = serde_json::from_value(v1_json).unwrap();
    assert!(!acl.nodes[0].comment);
    assert_eq!(acl.nodes[0].expires_ms, None);
    assert!(!acl.links[0].comment);
    assert_eq!(acl.links[0].expires_ms, None);

    // Commenter node with expires_ms round-trips cleanly.
    let mut acl2 = acl;
    acl2.nodes[0].comment = true;
    acl2.nodes[0].expires_ms = Some(1_900_000_000_000);
    acl2.links[0].comment = true;
    let raw = serde_json::to_vec(&acl2).unwrap();
    let parsed: Acl = serde_json::from_slice(&raw).unwrap();
    assert_eq!(parsed, acl2);
}

// Test 2: node_dh symmetry, invalid/low-order rejection, seal/open for device & link keys, Device::dh path.
#[test]
fn dh_and_seal_open() {
    let alice = [0x11u8; 32];
    let bob = [0x22u8; 32];
    let alice_pub = SigningKey::from_bytes(&alice).verifying_key().to_bytes();
    let bob_pub = SigningKey::from_bytes(&bob).verifying_key().to_bytes();

    let s_ab = keys::node_dh(&alice, &bob_pub).expect("valid DH");
    let s_ba = keys::node_dh(&bob, &alice_pub).expect("valid DH");
    assert_eq!(s_ab, s_ba);

    // Non-point: y = 2 is not on Ed25519.
    let mut not_a_point = [0u8; 32];
    not_a_point[0] = 2;
    assert!(VerifyingKey::from_bytes(&not_a_point).is_err());
    assert!(keys::node_dh(&alice, &not_a_point).is_none());
    assert!(keys::seal(&not_a_point, &[1; 16], 1, &[7; 32]).is_err());

    // Low-order Edwards points (identity, order 2, order 4, order 8).
    let low_order_points: [[u8; 32]; 5] = [
        {
            let mut p = [0u8; 32];
            p[0] = 1; // (0, 1) identity
            p
        },
        [
            0xec, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
        ], // (0, -1) order 2
        [0u8; 32], // order 4
        {
            let mut p = [0u8; 32];
            p[31] = 0x80; // order 4
            p
        },
        [
            0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10, 0x67, 0x0f,
            0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77, 0x92, 0xac, 0x03, 0x7a,
        ], // order 8
    ];
    for p in &low_order_points {
        assert!(keys::node_dh(&alice, p).is_none(), "low-order point must return None");
        assert!(keys::seal(p, &[1; 16], 1, &[7; 32]).is_err());
        let mut sealed_low = [0u8; 80];
        sealed_low[..32].copy_from_slice(p);
        assert!(keys::open(&bob, &[1; 16], 1, &sealed_low).is_err());
        assert!(keys::open_with_dh(&bob_pub, |e| keys::node_dh(&bob, e), &[1; 16], 1, &sealed_low).is_err());
    }

    // Seal/open for a device key.
    let kid = [0x42u8; 16];
    let bck = keys::random32();
    let sealed = keys::seal(&bob_pub, &kid, 1, &bck).unwrap();
    assert_eq!(keys::open(&bob, &kid, 1, &sealed).unwrap(), bck);

    // Same dh(E) path a Device makes; E is a valid compressed Edwards key.
    let mut saw_ephemeral = None;
    let opened = keys::open_with_dh(
        &bob_pub,
        |e| {
            saw_ephemeral = Some(*e);
            assert!(VerifyingKey::from_bytes(e).is_ok(), "E must be compressed Edwards");
            keys::node_dh(&bob, e)
        },
        &kid,
        1,
        &sealed,
    )
    .unwrap();
    assert_eq!(opened, bck);
    assert_eq!(saw_ephemeral.unwrap(), sealed[..32]);

    // Wrong key, changed keep id, changed epoch each fail.
    assert!(keys::open(&alice, &kid, 1, &sealed).is_err());
    let mut bad_kid = kid;
    bad_kid[0] ^= 1;
    assert!(keys::open(&bob, &bad_kid, 1, &sealed).is_err());
    assert!(keys::open(&bob, &kid, 2, &sealed).is_err());

    // Seal/open for a link key.
    let lkey = keys::link_key("board-1", "lnk-1", "sec-1");
    let lpub = lkey.verifying_key().to_bytes();
    let sealed_link = keys::seal(&lpub, &kid, 3, &bck).unwrap();
    assert_eq!(keys::open(&lkey.to_bytes(), &kid, 3, &sealed_link).unwrap(), bck);
}

// Test 3: prev_keys and seal_vv.
#[test]
fn prev_keys_and_seal_vv() {
    let kid = [0x55u8; 16];
    let k1 = [0x01u8; 32];
    let k2 = [0x02u8; 32];
    let k3 = [0x03u8; 32];

    let blob3 = keys::prev_keys_seal(&k3, &kid, 3, &[k1, k2]);
    let opened = keys::prev_keys_open(&k3, &kid, 3, &blob3).unwrap();
    assert_eq!(opened, vec![k1, k2]);
    assert!(keys::prev_keys_open(&k2, &kid, 3, &blob3).is_err());
    assert!(keys::prev_keys_open(&k2, &kid, 2, &blob3).is_err());
    assert!(keys::prev_keys_open(&k3, &kid, 2, &blob3).is_err());

    let vv = b"loro-version-vector-bytes";
    let sealed_vv = keys::seal_vv(&k3, &kid, 3, vv);
    assert_eq!(keys::open_vv(&k3, &kid, 3, &sealed_vv).unwrap(), vv);
    assert!(keys::open_vv(&k2, &kid, 3, &sealed_vv).is_err());
    assert!(keys::open_vv(&k3, &kid, 2, &sealed_vv).is_err());
    let mut other_kid = kid;
    other_kid[15] ^= 1;
    assert!(keys::open_vv(&k3, &other_kid, 3, &sealed_vv).is_err());
}

// Test 4: Record sign/verify, tampering, and unknown extra field exact-bytes rule.
#[test]
fn record_sign_verify_and_extra_field() {
    let founder = key_from(0x10);
    let fpub = founder.verifying_key().to_bytes();
    let link = keys::link_key("board-a", "l1", "s1");
    let lpub = link.verifying_key().to_bytes();
    let salt = keys::keep_salt("board-a");
    let id_hash = keys::link_id_hash(&salt, "l1");
    let head = make_head("board-a", &founder, &founder, vec![fpub], vec![fpub], 1, 1, 1);
    let acl = make_acl(&head.keep_id, 1, &[0xaa; 32], fpub, lpub, id_hash);

    let signed = record::sign(&head, &acl, &founder).unwrap();
    let (vh, va) = record::verify(&signed).unwrap();
    assert_eq!(vh.keep_id, head.keep_id);
    assert_eq!(va.node(&fpub).unwrap().key, fpub);
    assert_eq!(va.link(&lpub).unwrap().id_hash, id_hash);
    assert_eq!(va.link_by_id_hash(&id_hash).unwrap().key, lpub);

    // One changed byte in head fails.
    let mut bad_head = signed.clone();
    bad_head.head[2] ^= 0x01;
    assert!(record::verify(&bad_head).is_err());

    // One changed byte in acl fails.
    let mut bad_acl = signed.clone();
    bad_acl.acl[2] ^= 0x01;
    assert!(record::verify(&bad_acl).is_err());

    // Head with an unknown extra field verifies over exact bytes and parses cleanly.
    let mut val: serde_json::Value = serde_json::from_slice(&signed.head).unwrap();
    val.as_object_mut()
        .unwrap()
        .insert("futureField".into(), serde_json::json!({"nested": [1, 2, 3]}));
    let extra_head_bytes = serde_json::to_vec(&val).unwrap();
    let extra_sig = founder.sign(&record::head_signing_bytes(&extra_head_bytes)).to_bytes();
    let extra_rec = SignedKeep {
        head: extra_head_bytes,
        sig: extra_sig,
        acl: signed.acl.clone(),
    };
    let (eh, ea) = record::verify(&extra_rec).unwrap();
    assert_eq!(eh.keep_id, head.keep_id);
    assert_eq!(ea, va);

    // moved without off = true is rejected.
    let mut moved_while_on = head.clone();
    moved_while_on.off = false;
    moved_while_on.moved = Some([0x77; 16]);
    let rec_moved_on = record::sign(&moved_while_on, &acl, &founder).unwrap();
    assert!(record::verify(&rec_moved_on).is_err());
}

// Test 5: verify_first checks.
#[test]
fn record_verify_first() {
    let founder = key_from(0x11);
    let other = key_from(0x12);
    let fpub = founder.verifying_key().to_bytes();
    let opub = other.verifying_key().to_bytes();
    let salt = keys::keep_salt("board-1");
    let other_salt = keys::keep_salt("board-2");
    let acl = Acl::default();

    let head = make_head("board-1", &founder, &founder, vec![fpub], vec![fpub], 1, 1, 1);
    let rec = record::sign(&head, &acl, &founder).unwrap();
    assert!(record::verify_first(&rec, None).is_ok());
    assert!(record::verify_first(&rec, Some(&salt)).is_ok());

    // Refused when expected_salt is another board's salt.
    assert!(record::verify_first(&rec, Some(&other_salt)).is_err());

    // Refused when keep_id does not fit salt and founder.
    let mut bad_kid = head.clone();
    bad_kid.keep_id[0] ^= 0xff;
    let rec_bad_kid = record::sign(&bad_kid, &acl, &founder).unwrap();
    assert!(record::verify_first(&rec_bad_kid, None).is_err());

    // Refused when signer is not founder.
    let bad_signer = make_head("board-1", &founder, &other, vec![fpub, opub], vec![fpub, opub], 1, 1, 1);
    let rec_bad_signer = record::sign(&bad_signer, &acl, &other).unwrap();
    assert!(record::verify_first(&rec_bad_signer, None).is_err());

    // Refused when accessRev is 0.
    let bad_arev = make_head("board-1", &founder, &founder, vec![fpub], vec![fpub], 1, 0, 1);
    let rec_bad_arev = record::sign(&bad_arev, &acl, &founder).unwrap();
    assert!(record::verify_first(&rec_bad_arev, None).is_err());

    // Refused when founder is not in owners.
    let bad_owners = make_head("board-1", &founder, &founder, vec![fpub], vec![opub], 1, 1, 1);
    let rec_bad_owners = record::sign(&bad_owners, &acl, &founder).unwrap();
    assert!(record::verify_first(&rec_bad_owners, None).is_err());
}

// Test 6: verify_next checks.
#[test]
fn record_verify_next() {
    let founder = key_from(0x21);
    let manager = key_from(0x22);
    let stranger = key_from(0x23);
    let guest = key_from(0x24);
    let fpub = founder.verifying_key().to_bytes();
    let mpub = manager.verifying_key().to_bytes();
    let spub = stranger.verifying_key().to_bytes();
    let gpub = guest.verifying_key().to_bytes();
    let bck1 = [0x11u8; 32];

    let h1 = make_head("board-x", &founder, &founder, vec![fpub, mpub], vec![fpub], 1, 5, 1);
    let acl1 = Acl {
        nodes: vec![NodeEntry {
            key: fpub,
            write: true,
            comment: false,
            expires_ms: None,
            wrap: keys::seal(&fpub, &h1.keep_id, 1, &bck1).unwrap(),
        }],
        ..Acl::default()
    };
    let r1 = record::sign(&h1, &acl1, &founder).unwrap();
    let (prev, _) = record::verify_first(&r1, Some(&keys::keep_salt("board-x"))).unwrap();

    // Manager may add a node.
    let mut acl2 = acl1.clone();
    acl2.nodes.push(NodeEntry {
        key: gpub,
        write: true,
        comment: false,
        expires_ms: None,
        wrap: keys::seal(&gpub, &h1.keep_id, 1, &bck1).unwrap(),
    });
    let h2_mgr = make_head("board-x", &founder, &manager, vec![fpub, mpub], vec![fpub], 2, 6, 1);
    let r2_mgr = record::sign(&h2_mgr, &acl2, &manager).unwrap();
    assert!(record::verify_next(&prev, &r2_mgr).is_ok());

    // Manager may NOT change signers, owners, keeper, off, or moved.
    let mut bad = h2_mgr.clone();
    bad.signers.push(spub);
    assert!(record::verify_next(&prev, &record::sign(&bad, &acl2, &manager).unwrap()).is_err());

    let mut bad = h2_mgr.clone();
    bad.owners.push(mpub);
    assert!(record::verify_next(&prev, &record::sign(&bad, &acl2, &manager).unwrap()).is_err());

    let mut bad = h2_mgr.clone();
    bad.keeper.relay = "https://other.example/".into();
    assert!(record::verify_next(&prev, &record::sign(&bad, &acl2, &manager).unwrap()).is_err());

    let mut bad = h2_mgr.clone();
    bad.off = true;
    assert!(record::verify_next(&prev, &record::sign(&bad, &acl2, &manager).unwrap()).is_err());

    let mut bad = h2_mgr.clone();
    bad.off = true;
    bad.moved = Some([0x77; 16]);
    assert!(record::verify_next(&prev, &record::sign(&bad, &acl2, &manager).unwrap()).is_err());

    // Owner MAY change signers, owners, keeper, off, moved, and bump epoch by 1.
    let mut h2_owner = make_head("board-x", &founder, &founder, vec![fpub, spub], vec![fpub, spub], 2, 6, 2);
    h2_owner.keeper.relay = "https://new-relay.example/".into();
    h2_owner.off = true;
    h2_owner.moved = Some([0x77; 16]);
    assert!(record::verify_next(&prev, &record::sign(&h2_owner, &acl2, &founder).unwrap()).is_ok());

    // Skipped rev refused.
    let h_skip = make_head("board-x", &founder, &founder, vec![fpub, mpub], vec![fpub], 3, 6, 1);
    assert!(record::verify_next(&prev, &record::sign(&h_skip, &acl2, &founder).unwrap()).is_err());

    // Epoch jump of 2 refused.
    let h_jump = make_head("board-x", &founder, &founder, vec![fpub, mpub], vec![fpub], 2, 6, 3);
    assert!(record::verify_next(&prev, &record::sign(&h_jump, &acl2, &founder).unwrap()).is_err());

    // Signer missing from previous signers refused.
    let h_stranger = make_head("board-x", &founder, &stranger, vec![fpub, mpub], vec![fpub], 2, 6, 1);
    assert!(record::verify_next(&prev, &record::sign(&h_stranger, &acl2, &stranger).unwrap()).is_err());

    // accessRev below previous one refused.
    let h_low_arev = make_head("board-x", &founder, &founder, vec![fpub, mpub], vec![fpub], 2, 4, 1);
    assert!(record::verify_next(&prev, &record::sign(&h_low_arev, &acl2, &founder).unwrap()).is_err());

    // Changed founder refused.
    let h_founder = make_head("board-x", &stranger, &founder, vec![fpub, mpub], vec![fpub], 2, 6, 1);
    assert!(record::verify_next(&prev, &record::sign(&h_founder, &acl2, &founder).unwrap()).is_err());

    // Changed salt refused.
    let h_salt = make_head("board-other", &founder, &founder, vec![fpub, mpub], vec![fpub], 2, 6, 1);
    assert!(record::verify_next(&prev, &record::sign(&h_salt, &acl2, &founder).unwrap()).is_err());
}

// Test 7: Entry seal, verify, open, tampering, and wrong epoch key.
#[test]
fn entry_seal_verify_open() {
    let author = key_from(0x31);
    let kid = [0xab; 16];
    let bck1 = [0x11; 32];
    let bck2 = [0x22; 32];
    let payload = Payload {
        node: author.verifying_key().to_bytes(),
        name: "Ada".into(),
        doc: b"loro-snapshot-bytes".to_vec(),
    };

    let entry = entry::seal_entry(&kid, KIND_SNAPSHOT, 1, 42, &bck1, &payload, &author).unwrap();
    entry::verify_entry(&kid, &entry).unwrap();
    assert_eq!(entry::open_entry(&kid, &bck1, &entry).unwrap(), payload);

    // Update entry also round-trips.
    let upd = entry::seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &payload, &author).unwrap();
    assert_eq!(entry::open_entry(&kid, &bck1, &upd).unwrap(), payload);

    for (kind, covers) in [(KIND_COMMENT_UPDATE, 0), (KIND_COMMENT_SNAPSHOT, 42)] {
        let comment = entry::seal_entry(&kid, kind, 1, covers, &bck1, &payload, &author).unwrap();
        let decoded: Entry = wire::decode(&wire::encode(&comment).unwrap()).unwrap();
        assert_eq!(decoded, comment);
        assert_eq!(entry::open_entry(&kid, &bck1, &decoded).unwrap(), payload);

        let entry_key = *blake3::keyed_hash(&keys::comments_key(&bck1), &comment.salt).as_bytes();
        let mut aad = [0u8; 61];
        aad[..16].copy_from_slice(&kid);
        aad[16] = kind;
        aad[17..21].copy_from_slice(&1u32.to_be_bytes());
        aad[21..29].copy_from_slice(&covers.to_be_bytes());
        aad[29..].copy_from_slice(&comment.author);
        let plaintext = postcard::to_stdvec(&payload).unwrap();
        assert_eq!(comment.ct, keys::aead_seal(&entry_key, &[0u8; 12], &aad, &plaintext));
        let board_entry_key = *blake3::keyed_hash(&keys::doc_key(&bck1), &comment.salt).as_bytes();
        assert!(keys::aead_open(&board_entry_key, &[0u8; 12], &aad, &comment.ct).is_err());
    }

    // Changed ct fails signature.
    let mut bad = entry.clone();
    bad.ct[0] ^= 1;
    assert!(entry::verify_entry(&kid, &bad).is_err());
    assert!(entry::open_entry(&kid, &bck1, &bad).is_err());

    // Changed covers fails signature.
    let mut bad = entry.clone();
    bad.covers = 43;
    assert!(entry::verify_entry(&kid, &bad).is_err());

    // Changed epoch fails signature.
    let mut bad = entry.clone();
    bad.epoch = 2;
    assert!(entry::verify_entry(&kid, &bad).is_err());

    // Wrong epoch key fails open.
    assert!(entry::open_entry(&kid, &bck2, &entry).is_err());

    // Wrong keep_id fails verify and open.
    let mut other_kid = kid;
    other_kid[0] ^= 1;
    assert!(entry::verify_entry(&other_kid, &entry).is_err());
    assert!(entry::open_entry(&other_kid, &bck1, &entry).is_err());

    // Updates with a coverage watermark are rejected on seal and verify.
    for kind in [KIND_UPDATE, KIND_COMMENT_UPDATE] {
        assert!(entry::seal_entry(&kid, kind, 1, 1, &bck1, &payload, &author).is_err());
        let mut bad_upd = Entry { kind, covers: 1, ..upd.clone() };
        bad_upd.sig = author.sign(&entry::entry_signing_bytes(&kid, &bad_upd)).to_bytes();
        assert!(entry::verify_entry(&kid, &bad_upd).is_err());
    }

    // Payload name > MAX_PAYLOAD_NAME_CHARS is rejected on seal and open.
    let long_payload = Payload {
        node: author.verifying_key().to_bytes(),
        name: "a".repeat(MAX_PAYLOAD_NAME_CHARS + 1),
        doc: b"x".to_vec(),
    };
    assert!(entry::seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &long_payload, &author).is_err());
    let salt = keys::random24();
    let entry_key = *blake3::keyed_hash(&keys::doc_key(&bck1), &salt).as_bytes();
    let mut aad = [0u8; 61];
    aad[..16].copy_from_slice(&kid);
    aad[16] = KIND_UPDATE;
    aad[17..21].copy_from_slice(&1u32.to_be_bytes());
    aad[21..29].copy_from_slice(&0u64.to_be_bytes());
    aad[29..61].copy_from_slice(&author.verifying_key().to_bytes());
    let ct = keys::aead_seal(&entry_key, &[0u8; 12], &aad, &postcard::to_stdvec(&long_payload).unwrap());
    let mut long_entry = Entry {
        kind: KIND_UPDATE,
        epoch: 1,
        covers: 0,
        author: author.verifying_key().to_bytes(),
        salt,
        ct,
        sig: [0u8; 64],
    };
    long_entry.sig = author.sign(&entry::entry_signing_bytes(&kid, &long_entry)).to_bytes();
    assert!(entry::open_entry(&kid, &bck1, &long_entry).is_err());
}

fn encrypt_bytes(key: [u8; 32], bid: [u8; 16], data: &[u8]) -> Vec<u8> {
    let mut enc = Encryptor::new(key, bid, data.len() as u64).unwrap();
    let mut ct = Vec::new();
    // Feed in uneven chunks to exercise streaming buffering.
    for slice in data.chunks(13_007) {
        enc.push(slice, &mut ct).unwrap();
    }
    enc.finish(&mut ct).unwrap();
    ct
}

fn decrypt_bytes(key: [u8; 32], bid: [u8; 16], ct: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut dec = Decryptor::new(key, bid, ct.len() as u64)?;
    let mut pt = Vec::new();
    for slice in ct.chunks(11_003) {
        dec.push(slice, &mut pt)?;
    }
    dec.finish()?;
    Ok(pt)
}

// Test 8: Blob determinism, Padme boundary, tampering, bad length/padding, resume from chunk 1.
#[test]
fn blob_encrypt_decrypt_and_checks() {
    let bck = [0x44u8; 32];
    let file_hash = [0x55u8; 32];
    let bid = blob::blob_id(&bck, &file_hash);
    let bkey = blob::blob_key(&bck, &file_hash);

    // 65,528 + 8 is exactly one 64 KiB chunk.
    assert_eq!(blob::padded_len(65_528 + 8), BLOB_CHUNK as u64);

    // Same file and key give identical ciphertext twice.
    let sample: Vec<u8> = (0..1000).map(|i| (i * 31) as u8).collect();
    let ct1 = encrypt_bytes(bkey, bid, &sample);
    let ct2 = encrypt_bytes(bkey, bid, &sample);
    assert_eq!(ct1, ct2);

    // Round trip for all required sizes and ciphertext_len check.
    for &size in &[0usize, 1, 65_528, 65_529, 65_536, 65_537, 1_000_000] {
        let data: Vec<u8> = (0..size).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        let ct = encrypt_bytes(bkey, bid, &data);
        assert_eq!(ct.len() as u64, blob::ciphertext_len(size as u64), "size={size}");
        let pt = decrypt_bytes(bkey, bid, &ct).unwrap();
        assert_eq!(pt, data, "round trip failed for size={size}");
    }

    // Multi-chunk blob for tamper & resume tests.
    let big: Vec<u8> = (0..200_000).map(|i| ((i * 17 + 3) & 0xff) as u8).collect();
    let ct_big = encrypt_bytes(bkey, bid, &big);
    assert!(ct_big.len() > 2 * CIPHER_CHUNK);

    // Cut ciphertext fails.
    assert!(decrypt_bytes(bkey, bid, &ct_big[..ct_big.len() - 1]).is_err());
    {
        let mut dec = Decryptor::new(bkey, bid, ct_big.len() as u64).unwrap();
        let mut out = Vec::new();
        dec.push(&ct_big[..ct_big.len() - 1], &mut out).unwrap();
        assert!(dec.finish().is_err());
    }

    // Two swapped chunks fail.
    let mut swapped = ct_big.clone();
    let (c0, rest) = swapped.split_at_mut(CIPHER_CHUNK);
    c0.swap_with_slice(&mut rest[..CIPHER_CHUNK]);
    assert!(decrypt_bytes(bkey, bid, &swapped).is_err());

    // Dropped last chunk fails (both with declared full length and truncated length).
    let last_start = (ct_big.len() / CIPHER_CHUNK) * CIPHER_CHUNK;
    let dropped = &ct_big[..last_start];
    assert!(decrypt_bytes(bkey, bid, dropped).is_err());
    {
        let mut dec = Decryptor::new(bkey, bid, ct_big.len() as u64).unwrap();
        let mut out = Vec::new();
        dec.push(dropped, &mut out).unwrap();
        assert!(dec.finish().is_err());
    }

    // Craft a chunk whose declared length field is larger than stream_len - 8.
    let mut bad_len_plain = vec![0u8; 16];
    bad_len_plain[..8].copy_from_slice(&9u64.to_be_bytes()); // stream_len - 8 = 8, declared = 9
    let nonce_last = {
        let mut n = [0u8; 12];
        n[11] = 1;
        n
    };
    let bad_len_ct = keys::aead_seal(&bkey, &nonce_last, &bid, &bad_len_plain);
    assert!(decrypt_bytes(bkey, bid, &bad_len_ct).is_err());

    // Craft a chunk with a non-zero padding byte (8 + 7 = 15, Padme length = 16 -> byte 15 is padding).
    let mut bad_pad_plain = vec![0u8; 16];
    bad_pad_plain[..8].copy_from_slice(&7u64.to_be_bytes());
    bad_pad_plain[8..15].copy_from_slice(b"abcdefg");
    bad_pad_plain[15] = 0x01; // non-zero padding byte
    let bad_pad_ct = keys::aead_seal(&bkey, &nonce_last, &bid, &bad_pad_plain);
    let err = decrypt_bytes(bkey, bid, &bad_pad_ct).unwrap_err();
    assert!(err.to_string().contains("non-zero padding"), "unexpected error: {err}");

    // Decrypting from the second chunk onward gives the same bytes as a full run.
    let mut dec_resume = Decryptor::from_chunk(bkey, bid, ct_big.len() as u64, 1, big.len() as u64).unwrap();
    let mut resumed_pt = Vec::new();
    dec_resume.push(&ct_big[CIPHER_CHUNK..], &mut resumed_pt).unwrap();
    dec_resume.finish().unwrap();
    assert_eq!(resumed_pt, &big[BLOB_CHUNK - 8..]);

    // Encrypting from the second chunk onward gives the exact same ciphertext tail.
    let mut enc_resume = Encryptor::from_chunk(bkey, bid, big.len() as u64, 1).unwrap();
    assert_eq!(enc_resume.file_offset() as usize, BLOB_CHUNK - 8);
    let mut resumed_ct = Vec::new();
    enc_resume.push(&big[enc_resume.file_offset() as usize..], &mut resumed_ct).unwrap();
    enc_resume.finish(&mut resumed_ct).unwrap();
    assert_eq!(resumed_ct, &ct_big[CIPHER_CHUNK..]);

    // Hostile total_ct_len values return Err without panicking.
    for &bad_total in &[0u64, 1, 16, 23, CIPHER_CHUNK as u64 + 1, CIPHER_CHUNK as u64 + TAG_LEN as u64] {
        assert!(Decryptor::new(bkey, bid, bad_total).is_err(), "bad_total={bad_total}");
    }
    assert!(Decryptor::new(bkey, bid, u64::MAX).is_err());
    assert!(Encryptor::new(bkey, bid, u64::MAX).is_err());
}

// Regression test for R0 finding 1: Decryptor must reject streams whose length does not match Padme.
#[test]
fn blob_rejects_inflated_padme_length() {
    let bck = [0x44u8; 32];
    let file_hash = [0x55u8; 32];
    let bid = blob::blob_id(&bck, &file_hash);
    let bkey = blob::blob_key(&bck, &file_hash);

    // 100-byte file -> stream_len(100) == 112. Inflate to 256 bytes in a single chunk.
    let mut inflated_single_pt = vec![0u8; 256];
    inflated_single_pt[..8].copy_from_slice(&100u64.to_be_bytes());
    let mut nonce_last = [0u8; 12];
    nonce_last[11] = 1;
    let inflated_single_ct = keys::aead_seal(&bkey, &nonce_last, &bid, &inflated_single_pt);
    assert!(decrypt_bytes(bkey, bid, &inflated_single_ct).is_err());

    // Inflate the same 100-byte file across 2 full 64 KiB chunks.
    let mut chunk0_pt = vec![0u8; BLOB_CHUNK];
    chunk0_pt[..8].copy_from_slice(&100u64.to_be_bytes());
    let chunk1_pt = vec![0u8; BLOB_CHUNK];
    let mut ct_two = keys::aead_seal(&bkey, &[0u8; 12], &bid, &chunk0_pt);
    let mut nonce_chunk1_last = [0u8; 12];
    nonce_chunk1_last[..8].copy_from_slice(&1u64.to_be_bytes());
    nonce_chunk1_last[11] = 1;
    ct_two.extend_from_slice(&keys::aead_seal(&bkey, &nonce_chunk1_last, &bid, &chunk1_pt));

    assert!(decrypt_bytes(bkey, bid, &ct_two).is_err());
    assert!(Decryptor::from_chunk(bkey, bid, ct_two.len() as u64, 1, 100).is_err());
}

// Regression test for R0 finding 2: verify_first and verify_next check head/chain rules before parsing acl.
#[test]
fn record_verify_first_and_next_check_head_before_parsing_acl() {
    let founder = key_from(0x41);
    let stranger = key_from(0x42);
    let fpub = founder.verifying_key().to_bytes();
    let other_salt = keys::keep_salt("board-other");
    let invalid_acl = b"not-valid-json".to_vec();
    let invalid_acl_hash = *blake3::hash(&invalid_acl).as_bytes();

    // verify_first with wrong expected_salt must fail on salt before attempting to parse acl JSON.
    let mut h1 = make_head("board-1", &founder, &founder, vec![fpub], vec![fpub], 1, 1, 1);
    h1.acl_hash = invalid_acl_hash;
    let h1_bytes = serde_json::to_vec(&h1).unwrap();
    let rec1 = SignedKeep {
        sig: founder.sign(&record::head_signing_bytes(&h1_bytes)).to_bytes(),
        head: h1_bytes,
        acl: invalid_acl.clone(),
    };
    let err1 = record::verify_first(&rec1, Some(&other_salt)).unwrap_err();
    assert!(!err1.is::<serde_json::Error>(), "parsed acl JSON before checking salt: {err1}");
    assert!(err1.to_string().contains("salt"), "unexpected error: {err1}");

    // verify_next with unauthorized signer must fail on signer before attempting to parse acl JSON.
    let valid_h1 = make_head("board-1", &founder, &founder, vec![fpub], vec![fpub], 1, 1, 1);
    let valid_r1 = record::sign(&valid_h1, &Acl::default(), &founder).unwrap();
    let (prev, _) = record::verify_first(&valid_r1, None).unwrap();

    let mut h2 = make_head("board-1", &founder, &stranger, vec![fpub], vec![fpub], 2, 1, 1);
    h2.acl_hash = invalid_acl_hash;
    let h2_bytes = serde_json::to_vec(&h2).unwrap();
    let rec2 = SignedKeep {
        sig: stranger.sign(&record::head_signing_bytes(&h2_bytes)).to_bytes(),
        head: h2_bytes,
        acl: invalid_acl,
    };
    let err2 = record::verify_next(&prev, &rec2).unwrap_err();
    assert!(!err2.is::<serde_json::Error>(), "parsed acl JSON before checking signer: {err2}");
    assert!(err2.to_string().contains("signer"), "unexpected error: {err2}");
}

// Regression test for R0 finding 3: Head invariants (owners subset of signers, >=1 counters, non-self moved, rev 1 rules).
#[test]
fn record_head_invariants() {
    let founder = key_from(0x51);
    let other = key_from(0x52);
    let fpub = founder.verifying_key().to_bytes();
    let opub = other.verifying_key().to_bytes();
    let acl = Acl::default();

    // Rev 1 with founder in owners but omitted from signers must fail.
    let h1_missing_signer = make_head("board-inv", &founder, &founder, vec![opub], vec![fpub], 1, 1, 1);
    let r1_missing_signer = record::sign(&h1_missing_signer, &acl, &founder).unwrap();
    assert!(record::verify(&r1_missing_signer).is_err());
    assert!(record::verify_first(&r1_missing_signer, None).is_err());

    // Standalone verify rejects rev == 0, epoch == 0, access_rev == 0.
    for (rev, arev, epoch) in [(0, 1, 1), (2, 1, 0), (2, 0, 1)] {
        let h = make_head("board-inv", &founder, &founder, vec![fpub], vec![fpub], rev, arev, epoch);
        let r = record::sign(&h, &acl, &founder).unwrap();
        assert!(record::verify(&r).is_err(), "expected failure for rev={rev} arev={arev} epoch={epoch}");
    }

    // Standalone verify on rev 1 enforces rev-1 rules (signer == founder, epoch == 1).
    let h1_wrong_signer = make_head("board-inv", &founder, &other, vec![fpub, opub], vec![fpub, opub], 1, 1, 1);
    assert!(record::verify(&record::sign(&h1_wrong_signer, &acl, &other).unwrap()).is_err());
    let h1_wrong_epoch = make_head("board-inv", &founder, &founder, vec![fpub], vec![fpub], 1, 1, 2);
    assert!(record::verify(&record::sign(&h1_wrong_epoch, &acl, &founder).unwrap()).is_err());

    // Valid rev 1 baseline for rev 2 checks.
    let h1 = make_head("board-inv", &founder, &founder, vec![fpub], vec![fpub], 1, 1, 1);
    let (prev, _) = record::verify_first(&record::sign(&h1, &acl, &founder).unwrap(), None).unwrap();

    // Empty owners or owners not a subset of signers rejected in verify and verify_next.
    let h2_empty_owners = make_head("board-inv", &founder, &founder, vec![fpub], vec![], 2, 1, 1);
    let r2_empty_owners = record::sign(&h2_empty_owners, &acl, &founder).unwrap();
    assert!(record::verify(&r2_empty_owners).is_err());
    assert!(record::verify_next(&prev, &r2_empty_owners).is_err());

    let h2_bad_subset = make_head("board-inv", &founder, &founder, vec![fpub], vec![fpub, opub], 2, 1, 1);
    let r2_bad_subset = record::sign(&h2_bad_subset, &acl, &founder).unwrap();
    assert!(record::verify(&r2_bad_subset).is_err());
    assert!(record::verify_next(&prev, &r2_bad_subset).is_err());

    // Self-referential moved rejected.
    let mut h2_self_moved = make_head("board-inv", &founder, &founder, vec![fpub], vec![fpub], 2, 1, 1);
    h2_self_moved.off = true;
    h2_self_moved.moved = Some(h2_self_moved.keep_id);
    let r2_self_moved = record::sign(&h2_self_moved, &acl, &founder).unwrap();
    assert!(record::verify(&r2_self_moved).is_err());
    assert!(record::verify_next(&prev, &r2_self_moved).is_err());
}

// Regression test for R0 finding 4: entry enforces epoch >= 1, MAX_ENTRY_BYTES, and MAX_SNAPSHOT_BYTES.
#[test]
fn entry_enforces_epoch_and_size_limits() {
    let author = key_from(0x61);
    let apub = author.verifying_key().to_bytes();
    let kid = [0xcd; 16];
    let bck = [0x33; 32];
    let small = Payload { node: apub, name: "Ada".into(), doc: vec![1, 2, 3] };

    // epoch == 0 rejected on seal, verify, and open.
    assert!(entry::seal_entry(&kid, KIND_UPDATE, 0, 0, &bck, &small, &author).is_err());
    assert!(entry::seal_entry(&kid, KIND_SNAPSHOT, 0, 1, &bck, &small, &author).is_err());

    let salt = keys::random24();
    let entry_key = *blake3::keyed_hash(&keys::doc_key(&bck), &salt).as_bytes();
    let mut aad = [0u8; 61];
    aad[..16].copy_from_slice(&kid);
    aad[16] = KIND_UPDATE;
    aad[17..21].copy_from_slice(&0u32.to_be_bytes());
    aad[21..29].copy_from_slice(&0u64.to_be_bytes());
    aad[29..61].copy_from_slice(&apub);
    let ct = keys::aead_seal(&entry_key, &[0u8; 12], &aad, &postcard::to_stdvec(&small).unwrap());
    let mut epoch0 = Entry { kind: KIND_UPDATE, epoch: 0, covers: 0, author: apub, salt, ct, sig: [0u8; 64] };
    epoch0.sig = author.sign(&entry::entry_signing_bytes(&kid, &epoch0)).to_bytes();
    assert!(entry::verify_entry(&kid, &epoch0).is_err());
    assert!(entry::open_entry(&kid, &bck, &epoch0).is_err());

    // Oversized update (> MAX_ENTRY_BYTES) rejected on seal, verify, and open.
    let big_upd_payload = Payload { node: apub, name: String::new(), doc: vec![0u8; MAX_ENTRY_BYTES] };
    assert!(entry::seal_entry(&kid, KIND_UPDATE, 1, 0, &bck, &big_upd_payload, &author).is_err());

    let mut big_upd = Entry {
        kind: KIND_UPDATE,
        epoch: 1,
        covers: 0,
        author: apub,
        salt: [0u8; 24],
        ct: vec![0u8; MAX_ENTRY_BYTES + 1],
        sig: [0u8; 64],
    };
    big_upd.sig = author.sign(&entry::entry_signing_bytes(&kid, &big_upd)).to_bytes();
    let err_upd = entry::verify_entry(&kid, &big_upd).unwrap_err();
    assert!(err_upd.to_string().contains("limit"), "unexpected error: {err_upd}");
    assert!(entry::open_entry(&kid, &bck, &big_upd).is_err());

    // Oversized snapshot (> MAX_SNAPSHOT_BYTES) rejected on seal and verify.
    let big_snap_payload = Payload { node: apub, name: String::new(), doc: vec![0u8; MAX_SNAPSHOT_BYTES] };
    assert!(entry::seal_entry(&kid, KIND_SNAPSHOT, 1, 1, &bck, &big_snap_payload, &author).is_err());

    let big_snap = Entry {
        kind: KIND_SNAPSHOT,
        epoch: 1,
        covers: 1,
        author: apub,
        salt: [0u8; 24],
        ct: vec![0u8; MAX_SNAPSHOT_BYTES + 1],
        sig: [0u8; 64],
    };
    let err_snap = entry::verify_entry(&kid, &big_snap).unwrap_err();
    assert!(err_snap.to_string().contains("limit"), "unexpected error: {err_snap}");
}

// Regression test for R0 finding 5: open_with_dh must reject an all-zero shared secret from dh callback.
#[test]
fn open_with_dh_rejects_all_zero_shared_secret() {
    let bob = [0x22u8; 32];
    let bob_pub = SigningKey::from_bytes(&bob).verifying_key().to_bytes();
    let kid = [0x42u8; 16];
    let bck = [0x99u8; 32];

    let e_pub = [0u8; 32];
    let mut input = [0u8; 96];
    input[..32].copy_from_slice(&[0u8; 32]);
    input[32..64].copy_from_slice(&e_pub);
    input[64..96].copy_from_slice(&bob_pub);
    let wrap_key = blake3::derive_key(keys::CTX_SEAL, &input);
    let mut aad = [0u8; 20];
    aad[..16].copy_from_slice(&kid);
    aad[16..].copy_from_slice(&1u32.to_be_bytes());
    let ct = keys::aead_seal(&wrap_key, &[0u8; 12], &aad, &bck);

    let mut sealed = [0u8; 80];
    sealed[..32].copy_from_slice(&e_pub);
    sealed[32..].copy_from_slice(&ct);

    assert!(keys::open_with_dh(&bob_pub, |_| Some([0u8; 32]), &kid, 1, &sealed).is_err());
}

// Test 10: Link proof binding to client, keeper, and keep id.
#[test]
fn link_proof_binding() {
    let lkey = keys::link_key("board-1", "lnk-1", "secret-1");
    let kid = [0x11u8; 16];
    let client = [0x22u8; 32];
    let other_client = [0x23u8; 32];
    let keeper = [0x33u8; 32];
    let other_keeper = [0x34u8; 32];

    let proof = wire::link_proof(&lkey, &kid, &client, &keeper);
    assert!(wire::verify_link_proof(&proof, &kid, &client, &keeper).is_ok());
    assert!(wire::verify_link_proof(&proof, &kid, &other_client, &keeper).is_err());
    assert!(wire::verify_link_proof(&proof, &kid, &client, &other_keeper).is_err());
    let mut other_kid = kid;
    other_kid[0] ^= 1;
    assert!(wire::verify_link_proof(&proof, &other_kid, &client, &keeper).is_err());
}

// ---------- account key and cards ----------

fn sample_card() -> Card {
    Card {
        v: account::CARD_VERSION,
        board: "board-1".into(),
        title: "Sổ tay \"A\"".into(),
        founder: [0x11; 32],
        keeper: sample_keeper(),
        access: vec![r#"{"rev":1}"#.into(), r#"{"rev":2}"#.into()],
        updated_ms: 1_800_000_000_000,
        color: Some("#aabbcc".into()),
        swatches: vec!["#aabbcc".into()],
    }
}

#[test]
fn board_key_and_cap_known_answers() {
    let ak = [0x77u8; 32];
    let key = |board| encode_hex(&account::board_key(&ak, board).verifying_key().to_bytes());
    assert_eq!(key("board-1"), "d4153e3d3bf8d5af8912a99cb234be4def2eefc51fecae30f0a3562e0f0e8948");
    assert_ne!(key("board-2"), key("board-1"));
    assert_eq!(&account::cap_account()[..], &blake3::hash(b"miref-cap:account-1").as_bytes()[..16]);
}

#[test]
fn card_round_trips_and_is_bound_to_key_and_board() {
    let (ak, keep) = ([0x77u8; 32], [0x42u8; 16]);
    let tail = sample_card();
    let one = Card { access: vec!["{}".into()], color: None, swatches: vec![], ..sample_card() };
    for card in [&tail, &one] {
        assert_eq!(&account::open_card(&ak, &keep, &account::seal_card(&ak, &keep, card)).unwrap(), card);
    }

    let sealed = account::seal_card(&ak, &keep, &tail);
    assert_ne!(sealed, account::seal_card(&ak, &keep, &tail), "a fresh salt per card");
    assert!(account::open_card(&[0x78; 32], &keep, &sealed).is_err());
    assert!(account::open_card(&ak, &[0x43; 16], &sealed).is_err());
    for at in [0, 1, 30, sealed.len() - 1] {
        let mut bad = sealed.clone();
        bad[at] ^= 1;
        assert!(account::open_card(&ak, &keep, &bad).is_err(), "byte {at}");
    }
    for len in [0, 1, 25, 40] {
        assert!(account::open_card(&ak, &keep, &sealed[..len]).is_err(), "length {len}");
    }
    let newer = account::seal_card(&ak, &keep, &Card { v: 2, ..sample_card() });
    assert!(account::open_card(&ak, &keep, &newer).is_err());
}

#[test]
fn card_size_is_padded_and_capped() {
    let (ak, keep) = ([0x77u8; 32], [0x42u8; 16]);
    let sealed_len = |card: &Card| account::seal_card(&ak, &keep, card).len();
    let overhead = 1 + 24 + 16;
    assert_eq!(sealed_len(&sample_card()), 1024 + overhead);
    assert_eq!(sealed_len(&Card { title: "a longer title".into(), ..sample_card() }), 1024 + overhead);

    let opened = |access: Vec<String>| {
        let sealed = account::seal_card(&ak, &keep, &Card { access, ..sample_card() });
        assert!(sealed.len() <= account::MAX_CARD_BYTES);
        account::open_card(&ak, &keep, &sealed).unwrap().access
    };
    // The oldest records go first; exactly the cap still fits.
    let record = |n: usize, c: char| c.to_string().repeat(n);
    let third = account::MAX_CARD_ACCESS_BYTES / 3;
    let fits = vec![record(third, 'b'), record(third, 'c'), record(third, 'd')];
    let mut over = fits.clone();
    over.insert(0, "a".into());
    assert_eq!(opened(over), fits);
    // Escaping doubles these: fewer fit than the cap on the records alone allows.
    assert_eq!(opened(vec![record(20_000, '"'); 2]).len(), 1);
    // The newest record always stays, even when the keeper will refuse the card.
    assert!(sealed_len(&Card { access: vec!["old".into(), record(70_000, 'x')], ..sample_card() }) > account::MAX_CARD_BYTES);
}

#[test]
fn acl_account_entry_is_optional_and_signed() {
    let founder = key_from(0x21);
    let fpub = founder.verifying_key().to_bytes();
    let abk = account::board_key(&[0x77; 32], "board-a");
    let abk_pub = abk.verifying_key().to_bytes();
    let head = make_head("board-a", &founder, &founder, vec![fpub, abk_pub], vec![fpub, abk_pub], 1, 1, 1);
    let (bck, kid) = ([0x31u8; 32], head.keep_id);
    let without = make_acl(&kid, 1, &bck, fpub, fpub, [1; 16]);
    let entry = AccountEntry { key: abk_pub, wrap: keys::seal(&abk_pub, &kid, 1, &bck).unwrap() };
    let with = Acl { account: Some(entry), ..without.clone() };

    for acl in [&without, &with] {
        let signed = record::sign(&head, acl, &founder).unwrap();
        let (_, got) = record::verify(&signed).unwrap();
        assert_eq!(&got, acl);
        assert_eq!(serde_json::to_vec(&got).unwrap(), signed.acl);
    }
    // Absent means absent: the bytes are those of a build that does not know the field.
    assert!(!serde_json::to_string(&without).unwrap().contains("account"));
    assert_eq!(serde_json::to_string(&Acl::default()).unwrap(), r#"{"nodes":[],"links":[],"prevKeys":"","sealVv":""}"#);

    // The account opens the board key and may sign the next record.
    assert_eq!(keys::open(&abk.to_bytes(), &kid, 1, &with.account.as_ref().unwrap().wrap).unwrap(), bck);
    let (prev, _) = record::verify(&record::sign(&head, &with, &founder).unwrap()).unwrap();
    let next = Head { rev: 2, signer: abk_pub, ..head };
    record::verify_next(&prev, &record::sign(&next, &with, &abk).unwrap()).unwrap();
}

// Review devsync-w1 #3: a signer cannot push accessRev far ahead of every real access record.
#[test]
fn access_rev_may_not_jump_more_than_the_step() {
    let owner = SigningKey::from_bytes(&[7u8; 32]);
    let me = owner.verifying_key().to_bytes();
    let prev = make_head("board-1", &owner, &owner, vec![me], vec![me], 4, 10, 1);
    let next = |access_rev| make_head("board-1", &owner, &owner, vec![me], vec![me], 5, access_rev, 1);
    assert!(record::verify_head_next(&prev, &next(10 + record::MAX_ACCESS_REV_STEP)).is_ok());
    assert!(record::verify_head_next(&prev, &next(11 + record::MAX_ACCESS_REV_STEP)).is_err());
    assert!(record::verify_head_next(&prev, &next(u64::MAX)).is_err());
}
