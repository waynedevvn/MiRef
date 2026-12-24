//! Wire compatibility snapshot: freezes the exact postcard bytes for every
//! `Ctrl` variant, `BlobReq`, `BlobResp`, a ticket, and every `LiveFrame` shape.
//! Written before any W1 refactor and must remain byte-identical across targets
//! and iroh versions (spec §6.7, plan W1 step 1).

use crate::mesh::{FLAG_RELAY_ONLY, PeerEntry};
use crate::wire::{BlobReq, BlobResp, Ctrl, LIVE_MAX, LiveFrame, RtcEnvelope, RtcMsg, WirePresence};
use crate::{ALPN, UserInfo, decode_peer, encode_ticket};
use iroh::{EndpointAddr, SecretKey};
use std::net::SocketAddr;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len() % 2 == 0);
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn sample_user() -> UserInfo {
    UserInfo { user_id: "u-1".into(), name: "Ada".into(), color: [10, 20, 30] }
}

fn sample_presence() -> WirePresence {
    WirePresence {
        user: sample_user(),
        cursor: Some([12.5, -3.25]),
        drag_rect: Some([1.0, 2.0, 30.0, 40.0]),
        selection: vec!["item-a".into(), "item-b".into()],
        viewport: [-100.0, -50.0, 1280.0, 720.0],
    }
}

const CTRL_HELLO: &str = "0003752d31034164610a141e010123456789abcdef1032547698badcfe";
const CTRL_JOIN: &str = "0107626f6172642d3103010203";
const CTRL_LEAVE: &str = "0207626f6172642d31";
const CTRL_DOC: &str = "0307626f6172642d310a6c6f726f2d6279746573";
const CTRL_PRESENCE: &str = "0407626f6172642d3103752d31034164610a141e0100000000000029400000000000000ac001000000000000f03f00000000000000400000000000003e40000000000000444002066974656d2d61066974656d2d6200000000000059c000000000000049c000000000000094400000000000808640";
const CTRL_HAVE: &str = "0507626f6172642d31014061616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161";
const CTRL_ACCESS: &str = "0607626f6172642d310f7b226b696e64223a2270696e67227d";
const CTRL_PEERS: &str = "0707626f6172642d3102111111111111111111111111111111111111111111111111111111111111111100222222222222222222222222222222222222222222222222222222222222222201";
const CTRL_KEEP: &str = "0807626f6172642d310a6b6565702d6279746573";
const CTRL_PRESENCE_LIVE: &str = "0907626f6172642d3103752d31034164610a141e0100000000000029400000000000000ac001000000000000f03f00000000000000400000000000003e40000000000000444002066974656d2d61066974656d2d6200000000000059c000000000000049c0000000000000944000000000008086400301ab02";
const CTRL_COMMENTS_JOIN: &str = "0a07626f6172642d3103010203";
const CTRL_COMMENTS_DOC: &str = "0b07626f6172642d310d636f6d6d656e742d6279746573";

const CTRL_RTC_OFFER: &str = "0c0107626f6172642d31abababababababababababababababab0003763d30";
const CTRL_RTC_ANSWER: &str = "0c0107626f6172642d31abababababababababababababababab0103763d30";
const CTRL_RTC_ICE: &str = "0c0107626f6172642d31abababababababababababababababab020b63616e6469646174653a31013001";
const CTRL_RTC_ABORT: &str = "0c0107626f6172642d31abababababababababababababababab030c6e6f742d656c696769626c65";

const BLOB_REQ: &str = "07626f6172642d3140626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262628008";
const BLOB_RESP_OK: &str = "0080208008";
const BLOB_RESP_MISSING: &str = "01";

const TICKET: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c02002068747470733a2f2f72656c61792e6d697265662e6531382e75733a383434332f0100c0a8012ab1a803";

#[test]
fn alpn_is_frozen() {
    assert_eq!(ALPN, b"e18ref/2");
}

#[test]
fn ctrl_variants_match_wire_snapshot() {
    let user = sample_user();
    let tag: [u8; 16] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe];

    let hello = Ctrl::Hello { user: user.clone(), tags: vec![tag] };
    assert_eq!(hex(&postcard::to_stdvec(&hello).unwrap()), CTRL_HELLO);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_HELLO)).unwrap() {
        Ctrl::Hello { user: u, tags: t } => assert_eq!((u, t), (user.clone(), vec![tag])),
        other => panic!("unexpected variant: {other:?}"),
    }

    let join = Ctrl::Join { board: "board-1".into(), version: vec![1, 2, 3] };
    assert_eq!(hex(&postcard::to_stdvec(&join).unwrap()), CTRL_JOIN);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_JOIN)).unwrap() {
        Ctrl::Join { board, version } => assert_eq!((board.as_str(), version), ("board-1", vec![1, 2, 3])),
        other => panic!("unexpected variant: {other:?}"),
    }

    let leave = Ctrl::Leave { board: "board-1".into() };
    assert_eq!(hex(&postcard::to_stdvec(&leave).unwrap()), CTRL_LEAVE);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_LEAVE)).unwrap() {
        Ctrl::Leave { board } => assert_eq!(board, "board-1"),
        other => panic!("unexpected variant: {other:?}"),
    }

    let doc = Ctrl::Doc { board: "board-1".into(), bytes: b"loro-bytes".to_vec() };
    assert_eq!(hex(&postcard::to_stdvec(&doc).unwrap()), CTRL_DOC);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_DOC)).unwrap() {
        Ctrl::Doc { board, bytes } => assert_eq!((board.as_str(), bytes.as_slice()), ("board-1", b"loro-bytes".as_slice())),
        other => panic!("unexpected variant: {other:?}"),
    }

    let presence = Ctrl::Presence { board: "board-1".into(), presence: sample_presence() };
    assert_eq!(hex(&postcard::to_stdvec(&presence).unwrap()), CTRL_PRESENCE);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_PRESENCE)).unwrap() {
        Ctrl::Presence { board, presence: p } => assert_eq!((board.as_str(), p), ("board-1", sample_presence())),
        other => panic!("unexpected variant: {other:?}"),
    }

    let have = Ctrl::Have { board: "board-1".into(), hashes: vec!["a".repeat(64)] };
    assert_eq!(hex(&postcard::to_stdvec(&have).unwrap()), CTRL_HAVE);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_HAVE)).unwrap() {
        Ctrl::Have { board, hashes } => assert_eq!((board.as_str(), hashes), ("board-1", vec!["a".repeat(64)])),
        other => panic!("unexpected variant: {other:?}"),
    }

    let access = Ctrl::Access { board: "board-1".into(), bytes: br#"{"kind":"ping"}"#.to_vec() };
    assert_eq!(hex(&postcard::to_stdvec(&access).unwrap()), CTRL_ACCESS);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_ACCESS)).unwrap() {
        Ctrl::Access { board, bytes } => {
            assert_eq!((board.as_str(), bytes.as_slice()), ("board-1", br#"{"kind":"ping"}"#.as_slice()));
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    let nodes = vec![PeerEntry { id: [0x11; 32], flags: 0 }, PeerEntry { id: [0x22; 32], flags: FLAG_RELAY_ONLY }];
    let peers = Ctrl::Peers { board: "board-1".into(), nodes: nodes.clone() };
    assert_eq!(hex(&postcard::to_stdvec(&peers).unwrap()), CTRL_PEERS);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_PEERS)).unwrap() {
        Ctrl::Peers { board, nodes: n } => assert_eq!((board.as_str(), n), ("board-1", nodes)),
        other => panic!("unexpected variant: {other:?}"),
    }

    let keep = Ctrl::Keep { board: "board-1".into(), bytes: b"keep-bytes".to_vec() };
    assert_eq!(hex(&postcard::to_stdvec(&keep).unwrap()), CTRL_KEEP);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_KEEP)).unwrap() {
        Ctrl::Keep { board, bytes } => {
            assert_eq!((board.as_str(), bytes.as_slice()), ("board-1", b"keep-bytes".as_slice()));
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    let presence_live = Ctrl::PresenceLive {
        board: "board-1".into(),
        presence: sample_presence(),
        live: vec![0x01, 0xab, 0x02],
    };
    assert_eq!(hex(&postcard::to_stdvec(&presence_live).unwrap()), CTRL_PRESENCE_LIVE);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_PRESENCE_LIVE)).unwrap() {
        Ctrl::PresenceLive { board, presence: p, live } => {
            assert_eq!((board.as_str(), p, live), ("board-1", sample_presence(), vec![0x01, 0xab, 0x02]));
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    let comments_join = Ctrl::CommentsJoin { board: "board-1".into(), version: vec![1, 2, 3] };
    assert_eq!(hex(&postcard::to_stdvec(&comments_join).unwrap()), CTRL_COMMENTS_JOIN);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_COMMENTS_JOIN)).unwrap() {
        Ctrl::CommentsJoin { board, version } => assert_eq!((board.as_str(), version), ("board-1", vec![1, 2, 3])),
        other => panic!("unexpected variant: {other:?}"),
    }

    let comments_doc = Ctrl::CommentsDoc { board: "board-1".into(), bytes: b"comment-bytes".to_vec() };
    assert_eq!(hex(&postcard::to_stdvec(&comments_doc).unwrap()), CTRL_COMMENTS_DOC);
    match postcard::from_bytes::<Ctrl>(&unhex(CTRL_COMMENTS_DOC)).unwrap() {
        Ctrl::CommentsDoc { board, bytes } => {
            assert_eq!((board.as_str(), bytes.as_slice()), ("board-1", b"comment-bytes".as_slice()));
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn rtc_variants_match_wire_snapshot() {
    let rtc = |msg| Ctrl::Rtc(RtcEnvelope { version: 1, board: "board-1".into(), nonce: [0xab; 16], msg });
    let cases = [
        (rtc(RtcMsg::Offer { sdp: "v=0".into() }), CTRL_RTC_OFFER),
        (rtc(RtcMsg::Answer { sdp: "v=0".into() }), CTRL_RTC_ANSWER),
        (rtc(RtcMsg::Ice { candidate: "candidate:1".into(), mid: "0".into(), index: 1 }), CTRL_RTC_ICE),
        (rtc(RtcMsg::Abort { reason: "not-eligible".into() }), CTRL_RTC_ABORT),
    ];
    for (ctrl, expected) in cases {
        let bytes = postcard::to_stdvec(&ctrl).unwrap();
        assert_eq!(hex(&bytes), expected, "{ctrl:?}");
        let Ctrl::Rtc(decoded) = postcard::from_bytes::<Ctrl>(&unhex(expected)).unwrap() else { panic!("not Rtc") };
        let Ctrl::Rtc(original) = ctrl else { unreachable!() };
        assert_eq!(decoded, original);
    }
}

/// A build only knows the variants it was compiled with: a later variant (index
/// 13 here) fails to decode, which is why the control reader skips such frames
/// instead of ending the connection (spec 5.3).
#[test]
fn an_unknown_variant_is_not_decodable_but_the_next_frame_is() {
    assert!(postcard::from_bytes::<Ctrl>(&unhex("0d07626f6172642d3100")).is_err());
    assert!(matches!(postcard::from_bytes::<Ctrl>(&unhex(CTRL_LEAVE)).unwrap(), Ctrl::Leave { .. }));
}

#[test]
fn blob_messages_match_wire_snapshot() {
    let req = BlobReq { board: "board-1".into(), hash: "b".repeat(64), offset: 1024 };
    assert_eq!(hex(&postcard::to_stdvec(&req).unwrap()), BLOB_REQ);
    let dec_req: BlobReq = postcard::from_bytes(&unhex(BLOB_REQ)).unwrap();
    assert_eq!((dec_req.board.as_str(), dec_req.hash, dec_req.offset), ("board-1", "b".repeat(64), 1024));

    let ok = BlobResp::Ok { total: 4096, offset: 1024 };
    assert_eq!(hex(&postcard::to_stdvec(&ok).unwrap()), BLOB_RESP_OK);
    match postcard::from_bytes::<BlobResp>(&unhex(BLOB_RESP_OK)).unwrap() {
        BlobResp::Ok { total, offset } => assert_eq!((total, offset), (4096, 1024)),
        other => panic!("unexpected variant: {other:?}"),
    }

    let missing = BlobResp::Missing;
    assert_eq!(hex(&postcard::to_stdvec(&missing).unwrap()), BLOB_RESP_MISSING);
    assert!(matches!(postcard::from_bytes::<BlobResp>(&unhex(BLOB_RESP_MISSING)).unwrap(), BlobResp::Missing));
}

#[test]
fn ticket_matches_wire_snapshot() {
    let key = SecretKey::from_bytes(&[7; 32]);
    let relay: iroh::RelayUrl = "https://relay.miref.e18.us:8443/".parse().unwrap();
    let ip: SocketAddr = "192.168.1.42:54321".parse().unwrap();
    let addr = EndpointAddr::new(key.public()).with_relay_url(relay).with_ip_addr(ip);

    assert_eq!(encode_ticket(&addr), TICKET);
    assert_eq!(decode_peer(TICKET), Some(addr));
}

#[test]
fn live_frame_shapes_match_wire_snapshot() {
    assert_eq!(LIVE_MAX, 26);
    let shapes: &[(u8, usize, usize)] = &[
        (1, 2, 14),
        (2, 5, 26),
        (3, 2, 14),
        (4, 4, 22),
        (5, 4, 22),
        (6, 3, 18),
        (7, 2, 14),
        (8, 0, 6),
    ];
    for &(kind, values, expected_len) in shapes {
        let mut raw = vec![0x10 | kind, 0x34, 0x12, 0x00, 0x78, 0x56];
        for i in 0..values {
            raw.extend(((i as f32) + 0.5).to_le_bytes());
        }
        assert_eq!(raw.len(), expected_len);
        assert_eq!(LiveFrame::parse(&raw), Some(LiveFrame { kind, board: 0x1234, seq: 0x5678 }));
    }
}
