//! Wire compatibility snapshot: freezes the exact postcard bytes for every
//! `ToKeeper`, `FromKeeper`, and blob stream message variant (spec §7, plan K0 test 9).

use ref_keep::entry::{Entry, KIND_COMMENT_SNAPSHOT, KIND_COMMENT_UPDATE, KIND_SNAPSHOT, KIND_UPDATE};
use ref_keep::record::SignedKeep;
use ref_keep::wire::{
    ACCOUNT_NEEDED, BlobGet, BlobGetResp, BlobPut, BlobPutResp, BlobReq, CardRow, FromKeeper, Limits, LinkProof,
    REASON_LINK_EXPIRED, REASON_OK, REASON_STALE_EPOCH, REASON_STALE_REV, State, ToKeeper,
};
use ref_keep::{ALPN_KEEP, PROTOCOL_VERSION, cap_device_add, cap_keep, cap_keep_comments, encode_hex};

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2));
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn sample_keep() -> [u8; 16] {
    [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe]
}

fn sample_record() -> SignedKeep {
    SignedKeep {
        head: br#"{"v":1}"#.to_vec(),
        sig: [0xaa; 64],
        acl: br#"{"nodes":[]}"#.to_vec(),
    }
}

fn sample_entry(kind: u8, covers: u64) -> Entry {
    Entry {
        kind,
        epoch: 2,
        covers,
        author: [0x11; 32],
        salt: [0x22; 24],
        ct: vec![0x33, 0x44, 0x55],
        sig: [0xbb; 64],
    }
}

fn sample_state() -> State {
    State {
        rev: 3,
        epoch: 2,
        snap_seq: 10,
        head_seq: 15,
        log_bytes: 2048,
        blob_bytes: 65536,
    }
}

fn sample_proof() -> LinkProof {
    LinkProof {
        key: [0x44; 32],
        sig: [0x55; 64],
    }
}

const CAP_KEEP_HEX: &str = "f869a141365e51e249a70310b3553958";

const TO_HELLO: &str = "000101fefefefefefefefefefefefefefefefe";
const TO_OPEN: &str = "010123456789abcdef1032547698badcfe0144444444444444444444444444444444444444444444444444444444444444445555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555507";
const TO_CLOSE: &str = "020123456789abcdef1032547698badcfe";
const TO_PUT: &str = "030123456789abcdef1032547698badcfe09077b2276223a317daaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0c7b226e6f646573223a5b5d7d0101020a111111111111111111111111111111111111111111111111111111111111111122222222222222222222222222222222222222222222222203334455bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TO_APPEND: &str = "040123456789abcdef1032547698badcfe0a000200111111111111111111111111111111111111111111111111111111111111111122222222222222222222222222222222222222222222222203334455bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TO_COMPACT: &str = "050123456789abcdef1032547698badcfe0b01020a111111111111111111111111111111111111111111111111111111111111111122222222222222222222222222222222222222222222222203334455bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TO_HEADS: &str = "060123456789abcdef1032547698badcfe01";
const TO_BLOBS: &str = "070123456789abcdef1032547698badcfe";
const TO_ACCOUNT: &str = "0805746f6b2d31";

const FROM_HELLO: &str = "000101fefefefefefefefefefefefefefefefe808080028080802080808040808080800180808080088080101402";
const FROM_OPENED: &str = "010123456789abcdef1032547698badcfe077b2276223a317daaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0c7b226e6f646573223a5b5d7d03020a0f8010808004";
const FROM_REFUSED: &str = "020123456789abcdef1032547698badcfe03";
const FROM_RECORD: &str = "030123456789abcdef1032547698badcfe077b2276223a317daaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0c7b226e6f646573223a5b5d7d";
const FROM_ENTRY: &str = "040123456789abcdef1032547698badcfe0c000200111111111111111111111111111111111111111111111111111111111111111122222222222222222222222222222222222222222222222203334455bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const FROM_ACK: &str = "050a0c03020a0f8010808004";
const FROM_NACK: &str = "060a08";
const FROM_HEADS: &str = "070123456789abcdef1032547698badcfe01026831cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FROM_BLOBS: &str = "080123456789abcdef1032547698badcfe0177777777777777777777777777777777888888888888888801";
const FROM_ACCOUNT: &str = "090100";

const BLOB_REQ_GET: &str = "000123456789abcdef1032547698badcfe666666666666666666666666666666668008";
const BLOB_REQ_PUT: &str = "010123456789abcdef1032547698badcfe6666666666666666666666666666666680209999999999999999999999999999999999999999999999999999999999999999";
const BLOB_GET_OK: &str = "0080208008";
const BLOB_GET_MISSING: &str = "01";
const BLOB_GET_REFUSED: &str = "0203";
const BLOB_PUT_HAVE: &str = "00";
const BLOB_PUT_SEND: &str = "018004";
const BLOB_PUT_REFUSED: &str = "0203";

#[test]
fn alpn_and_cap_are_frozen() {
    assert_eq!(ALPN_KEEP, b"e18keep/1");
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(encode_hex(&cap_keep()), CAP_KEEP_HEX);
}

#[test]
fn to_keeper_variants_match_wire_snapshot() {
    let keep = sample_keep();
    let tag: [u8; 16] = [0xfe; 16];
    let rec = sample_record();
    let upd = sample_entry(KIND_UPDATE, 0);
    let snap = sample_entry(KIND_SNAPSHOT, 10);
    let proof = sample_proof();

    let cases: [(&str, ToKeeper, &str); 9] = [
        ("Hello", ToKeeper::Hello { v: 1, caps: vec![tag] }, TO_HELLO),
        ("Open", ToKeeper::Open { keep, proof: Some(proof), after: 7 }, TO_OPEN),
        ("Close", ToKeeper::Close { keep }, TO_CLOSE),
        ("Put", ToKeeper::Put { keep, tag: 9, record: rec, snapshot: Some(snap.clone()) }, TO_PUT),
        ("Append", ToKeeper::Append { keep, tag: 10, entry: upd }, TO_APPEND),
        ("Compact", ToKeeper::Compact { keep, tag: 11, entry: snap }, TO_COMPACT),
        ("Heads", ToKeeper::Heads { keep, from_rev: 1 }, TO_HEADS),
        ("Blobs", ToKeeper::Blobs { keep }, TO_BLOBS),
        ("Account", ToKeeper::Account { token: "tok-1".into() }, TO_ACCOUNT),
    ];

    for (name, msg, expected_hex) in cases {
        let encoded = postcard::to_stdvec(&msg).unwrap();
        assert_eq!(encode_hex(&encoded), expected_hex, "ToKeeper::{name} encode mismatch");
        let decoded: ToKeeper = postcard::from_bytes(&unhex(expected_hex)).unwrap();
        assert_eq!(decoded, msg, "ToKeeper::{name} decode mismatch");
    }
}

#[test]
fn from_keeper_variants_match_wire_snapshot() {
    let keep = sample_keep();
    let tag: [u8; 16] = [0xfe; 16];
    let rec = sample_record();
    let upd = sample_entry(KIND_UPDATE, 0);
    let state = sample_state();
    let limits = Limits { account: ACCOUNT_NEEDED, ..Limits::default() };

    let cases: [(&str, FromKeeper, &str); 10] = [
        ("Hello", FromKeeper::Hello { v: 1, caps: vec![tag], limits }, FROM_HELLO),
        ("Opened", FromKeeper::Opened { keep, record: rec.clone(), state }, FROM_OPENED),
        ("Refused", FromKeeper::Refused { keep, why: REASON_LINK_EXPIRED }, FROM_REFUSED),
        ("Record", FromKeeper::Record { keep, record: rec }, FROM_RECORD),
        ("Entry", FromKeeper::Entry { keep, seq: 12, entry: upd }, FROM_ENTRY),
        ("Ack", FromKeeper::Ack { tag: 10, seq: 12, state }, FROM_ACK),
        ("Nack", FromKeeper::Nack { tag: 10, why: REASON_STALE_EPOCH }, FROM_NACK),
        ("Heads", FromKeeper::Heads { keep, heads: vec![(b"h1".to_vec(), [0xcc; 64])] }, FROM_HEADS),
        ("Blobs", FromKeeper::Blobs { keep, ids: vec![([0x77; 16], [0x88; 8])], more: true }, FROM_BLOBS),
        ("Account", FromKeeper::Account { ok: true, why: REASON_OK }, FROM_ACCOUNT),
    ];

    for (name, msg, expected_hex) in cases {
        let encoded = postcard::to_stdvec(&msg).unwrap();
        assert_eq!(encode_hex(&encoded), expected_hex, "FromKeeper::{name} encode mismatch");
        let decoded: FromKeeper = postcard::from_bytes(&unhex(expected_hex)).unwrap();
        assert_eq!(decoded, msg, "FromKeeper::{name} decode mismatch");
    }
}

#[test]
fn blob_messages_match_wire_snapshot() {
    let keep = sample_keep();
    let req_get = BlobReq::Get(BlobGet { keep, id: [0x66; 16], offset: 1024 });
    let req_put = BlobReq::Put(BlobPut { keep, id: [0x66; 16], total: 4096, hash: [0x99; 32] });

    assert_eq!(encode_hex(&postcard::to_stdvec(&req_get).unwrap()), BLOB_REQ_GET);
    assert_eq!(postcard::from_bytes::<BlobReq>(&unhex(BLOB_REQ_GET)).unwrap(), req_get);

    assert_eq!(encode_hex(&postcard::to_stdvec(&req_put).unwrap()), BLOB_REQ_PUT);
    assert_eq!(postcard::from_bytes::<BlobReq>(&unhex(BLOB_REQ_PUT)).unwrap(), req_put);

    let get_ok = BlobGetResp::Ok { total: 4096, offset: 1024 };
    assert_eq!(encode_hex(&postcard::to_stdvec(&get_ok).unwrap()), BLOB_GET_OK);
    assert_eq!(postcard::from_bytes::<BlobGetResp>(&unhex(BLOB_GET_OK)).unwrap(), get_ok);

    assert_eq!(encode_hex(&postcard::to_stdvec(&BlobGetResp::Missing).unwrap()), BLOB_GET_MISSING);
    assert_eq!(postcard::from_bytes::<BlobGetResp>(&unhex(BLOB_GET_MISSING)).unwrap(), BlobGetResp::Missing);

    let get_refused = BlobGetResp::Refused { why: REASON_LINK_EXPIRED };
    assert_eq!(encode_hex(&postcard::to_stdvec(&get_refused).unwrap()), BLOB_GET_REFUSED);
    assert_eq!(postcard::from_bytes::<BlobGetResp>(&unhex(BLOB_GET_REFUSED)).unwrap(), get_refused);

    assert_eq!(encode_hex(&postcard::to_stdvec(&BlobPutResp::Have).unwrap()), BLOB_PUT_HAVE);
    assert_eq!(postcard::from_bytes::<BlobPutResp>(&unhex(BLOB_PUT_HAVE)).unwrap(), BlobPutResp::Have);

    let put_send = BlobPutResp::Send { offset: 512 };
    assert_eq!(encode_hex(&postcard::to_stdvec(&put_send).unwrap()), BLOB_PUT_SEND);
    assert_eq!(postcard::from_bytes::<BlobPutResp>(&unhex(BLOB_PUT_SEND)).unwrap(), put_send);

    let put_refused = BlobPutResp::Refused { why: REASON_LINK_EXPIRED };
    assert_eq!(encode_hex(&postcard::to_stdvec(&put_refused).unwrap()), BLOB_PUT_REFUSED);
    assert_eq!(postcard::from_bytes::<BlobPutResp>(&unhex(BLOB_PUT_REFUSED)).unwrap(), put_refused);
}

#[test]
fn put_v2_and_comment_kinds_round_trip() {
    let keep = sample_keep();
    let rec = sample_record();
    let snap = sample_entry(KIND_SNAPSHOT, 10);
    let csnap = sample_entry(KIND_COMMENT_SNAPSHOT, 11);
    let cupd = sample_entry(KIND_COMMENT_UPDATE, 0);

    // PutV2 is appended at postcard discriminant index 9.
    let put_v2 = ToKeeper::PutV2 {
        keep,
        tag: 12,
        record: rec,
        snapshot: Some(snap),
        comment_snapshot: Some(csnap.clone()),
    };
    let encoded = postcard::to_stdvec(&put_v2).unwrap();
    assert_eq!(encoded[0], 9, "PutV2 must be at postcard variant index 9");
    assert_eq!(postcard::from_bytes::<ToKeeper>(&encoded).unwrap(), put_v2);

    // Comment kinds 2 and 3 round-trip across Append, Compact, and FromKeeper::Entry.
    let append_comment = ToKeeper::Append { keep, tag: 13, entry: cupd.clone() };
    assert_eq!(postcard::from_bytes::<ToKeeper>(&postcard::to_stdvec(&append_comment).unwrap()).unwrap(), append_comment);

    let compact_comment = ToKeeper::Compact { keep, tag: 14, entry: csnap };
    assert_eq!(postcard::from_bytes::<ToKeeper>(&postcard::to_stdvec(&compact_comment).unwrap()).unwrap(), compact_comment);

    let from_comment = FromKeeper::Entry { keep, seq: 15, entry: cupd };
    assert_eq!(postcard::from_bytes::<FromKeeper>(&postcard::to_stdvec(&from_comment).unwrap()).unwrap(), from_comment);

    // CAP_KEEP_COMMENTS is distinct from CAP_KEEP and matches blake3("miref-cap:keep-comments-1")[..16].
    assert_ne!(cap_keep_comments(), cap_keep());
    let expected = blake3::hash(b"miref-cap:keep-comments-1");
    assert_eq!(&cap_keep_comments()[..], &expected.as_bytes()[..16]);
}

#[test]
fn unknown_future_variants_fail_to_decode_while_known_frames_still_decode() {
    assert!(postcard::from_bytes::<ToKeeper>(&unhex("0900")).is_err());
    assert!(postcard::from_bytes::<ToKeeper>(&unhex("0a00")).is_err());
    assert!(postcard::from_bytes::<FromKeeper>(&unhex("0a00")).is_err());
    assert!(matches!(postcard::from_bytes::<ToKeeper>(&unhex(TO_CLOSE)).unwrap(), ToKeeper::Close { .. }));
    assert!(matches!(postcard::from_bytes::<FromKeeper>(&unhex(FROM_NACK)).unwrap(), FromKeeper::Nack { .. }));
}

// Account devices and cards, appended after `PutV2` and `FromKeeper::Account`.
#[test]
fn card_messages_match_wire_snapshot() {
    const KEEP: &str = "0123456789abcdef1032547698badcfe";
    let keep = sample_keep();
    let card = vec![0x01, 0x02, 0x03];
    for (msg, expected) in [
        (ToKeeper::CardPut { keep, base: 300, rev: 301, card: card.clone() }, format!("0a{KEEP}ac02ad0203010203")),
        (ToKeeper::CardGet { keep }, format!("0b{KEEP}")),
        (ToKeeper::Mine, "0c".to_owned()),
    ] {
        assert_eq!(encode_hex(&postcard::to_stdvec(&msg).unwrap()), expected, "{msg:?}");
        assert_eq!(postcard::from_bytes::<ToKeeper>(&unhex(&expected)).unwrap(), msg);
    }
    let cards = vec![CardRow { keep, rev: 5, card: card.clone() }];
    for (msg, expected) in [
        (FromKeeper::Mine { cards, more: true, active: 19, off: 2, limit: 20 }, format!("0a01{KEEP}050301020301130214")),
        (FromKeeper::CardAck { keep, why: REASON_STALE_EPOCH, rev: 300 }, format!("0b{KEEP}08ac02")),
        (FromKeeper::Card { keep, rev: 5, card }, format!("0c{KEEP}0503010203")),
    ] {
        assert_eq!(encode_hex(&postcard::to_stdvec(&msg).unwrap()), expected, "{msg:?}");
        assert_eq!(postcard::from_bytes::<FromKeeper>(&unhex(&expected)).unwrap(), msg);
    }
    // The next free indices are still unknown (the key register and relay follow, see below).
    assert!(postcard::from_bytes::<ToKeeper>(&unhex("1100")).is_err());
    assert!(postcard::from_bytes::<FromKeeper>(&unhex("1200")).is_err());
}

// Account key register and add-device relay, appended after the card messages.
#[test]
fn device_messages_match_wire_snapshot() {
    const KEEP: &str = "0123456789abcdef1032547698badcfe";
    const KID: &str = "0102030405060708";
    let id = sample_keep();
    let kid = [1, 2, 3, 4, 5, 6, 7, 8];
    for (msg, expected) in [
        (ToKeeper::KeyReg { base: 0, r#gen: 300, kid }, format!("0d00ac02{KID}")),
        (ToKeeper::DeviceAsk { id, req: vec![0xaa, 0xbb] }, format!("0e{KEEP}02aabb")),
        (ToKeeper::DeviceAnswer { id, ans: vec![0xcc] }, format!("0f{KEEP}01cc")),
        (ToKeeper::AccountResume { sub: "12".into() }, "10023132".to_owned()),
    ] {
        assert_eq!(encode_hex(&postcard::to_stdvec(&msg).unwrap()), expected, "{msg:?}");
        assert_eq!(postcard::from_bytes::<ToKeeper>(&unhex(&expected)).unwrap(), msg);
    }
    for (msg, expected) in [
        (FromKeeper::KeyReg { why: REASON_STALE_REV, r#gen: 300, kid }, format!("0d07ac02{KID}")),
        (FromKeeper::DeviceAck { id, why: REASON_STALE_REV, left_ms: 600_000 }, format!("0e{KEEP}07c0cf24")),
        (
            FromKeeper::DeviceAsk { id, node: [0x11; 32], req: vec![0xaa], left_ms: 300 },
            format!("0f{KEEP}{}01aaac02", "11".repeat(32)),
        ),
        (
            FromKeeper::DeviceAnswer { id, from: [0x22; 32], ans: vec![0xcc] },
            format!("10{KEEP}{}01cc", "22".repeat(32)),
        ),
        (FromKeeper::DeviceGone { id }, format!("11{KEEP}")),
    ] {
        assert_eq!(encode_hex(&postcard::to_stdvec(&msg).unwrap()), expected, "{msg:?}");
        assert_eq!(postcard::from_bytes::<FromKeeper>(&unhex(&expected)).unwrap(), msg);
    }
}

#[test]
fn device_add_cap_is_the_named_hash() {
    assert_eq!(&cap_device_add()[..], &blake3::hash(b"miref-cap:device-add-1").as_bytes()[..16]);
    assert_ne!(cap_device_add(), cap_keep_comments());
}
