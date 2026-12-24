//! Messages on the wire: u32 big-endian length + postcard body.

use crate::mesh::PeerEntry;
use crate::{Presence, UserInfo};
use anyhow::{Result, bail};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Largest frame accepted (a whole-board doc or comments snapshot export fits easily).
pub(crate) const MAX_FRAME: u32 = 64 * 1024 * 1024;
/// Largest non-document known control frame (`Hello`, `Join`, `Leave`, `Have`, `Access`, `Peers`, `Keep`).
pub const MAX_CTRL_FRAME: u32 = 4 * 1024 * 1024;
/// Largest `Ctrl::Presence` frame buffered and decoded; oversized v1 presence frames (up to
/// [`MAX_FRAME`]) are drained with a small buffer and skipped so document sync stays open.
pub const MAX_PRESENCE_FRAME: u32 = 64 * 1024;
/// Largest `Ctrl::PresenceLive` frame accepted before buffering (`MAX_LIVE_PRESENCE_BYTES` + presence header).
pub const MAX_PRESENCE_LIVE_FRAME: u32 = crate::MAX_LIVE_PRESENCE_BYTES as u32 + MAX_PRESENCE_FRAME;
/// Largest unknown future `Ctrl` variant frame drained and skipped without closing the stream.
pub const MAX_UNKNOWN_CTRL_FRAME: u32 = 64 * 1024;
/// Maximum selection IDs retained while decoding `WirePresence::selection` (tail drained without allocation).
pub const MAX_WIRE_SELECTION_IDS: usize = 256;
/// Scratch buffer size used to drain skipped frames without large allocations.
const DRAIN_BUF_LEN: usize = 8 * 1024;

const CTRL_TAG_HELLO: u32 = 0;
const CTRL_TAG_JOIN: u32 = 1;
const CTRL_TAG_LEAVE: u32 = 2;
const CTRL_TAG_DOC: u32 = 3;
const CTRL_TAG_PRESENCE: u32 = 4;
const CTRL_TAG_HAVE: u32 = 5;
const CTRL_TAG_ACCESS: u32 = 6;
const CTRL_TAG_PEERS: u32 = 7;
const CTRL_TAG_KEEP: u32 = 8;
const CTRL_TAG_PRESENCE_LIVE: u32 = 9;
const CTRL_TAG_COMMENTS_JOIN: u32 = 10;
const CTRL_TAG_COMMENTS_DOC: u32 = 11;
const CTRL_TAG_RTC: u32 = 12;

/// `Ctrl::Rtc` envelope version.
pub const RTC_VERSION: u8 = 1;
/// Largest `Ctrl::Rtc` frame accepted, checked before the body is allocated.
pub const MAX_RTC_FRAME: u32 = 64 * 1024;
/// Largest session description carried by `RtcMsg::Offer` / `Answer`.
pub const MAX_RTC_SDP: usize = 32 * 1024;
/// Largest ICE candidate line carried by `RtcMsg::Ice`.
pub const MAX_RTC_CANDIDATE: usize = 2 * 1024;
/// Largest media id (`mid`) of an ICE candidate.
pub const MAX_RTC_MID: usize = 64;
/// Largest `RtcMsg::Abort` reason.
pub const MAX_RTC_REASON: usize = 32;
/// Largest board name in a `Ctrl::Rtc` envelope.
pub const MAX_RTC_BOARD: usize = 1024;

/// Per-variant frame size bound enforced after decoding the canonical postcard varint discriminant,
/// before allocating the frame buffer. Only [`Ctrl::Doc`] and [`Ctrl::CommentsDoc`] retain [`MAX_FRAME`].
pub const fn max_ctrl_frame(tag: u32) -> u32 {
    match tag {
        CTRL_TAG_DOC => MAX_FRAME,
        CTRL_TAG_PRESENCE => MAX_PRESENCE_FRAME,
        CTRL_TAG_PRESENCE_LIVE => MAX_PRESENCE_LIVE_FRAME,
        CTRL_TAG_HELLO
        | CTRL_TAG_JOIN
        | CTRL_TAG_LEAVE
        | CTRL_TAG_HAVE
        | CTRL_TAG_ACCESS
        | CTRL_TAG_PEERS
        | CTRL_TAG_KEEP => MAX_CTRL_FRAME,
        CTRL_TAG_COMMENTS_JOIN => MAX_CTRL_FRAME,
        CTRL_TAG_COMMENTS_DOC => MAX_FRAME,
        CTRL_TAG_RTC => MAX_RTC_FRAME,
        _ => MAX_UNKNOWN_CTRL_FRAME,
    }
}

/// Zero-allocation serde type that consumes a wire string element and discards it
/// (postcard is not self-describing, so `serde::de::IgnoredAny` cannot skip string fields).
struct SkipStr;

impl<'de> Deserialize<'de> for SkipStr {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct SkipStrVisitor;
        impl<'de> serde::de::Visitor<'de> for SkipStrVisitor {
            type Value = SkipStr;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string")
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(SkipStr)
            }
            fn visit_borrowed_str<E: serde::de::Error>(self, _: &'de str) -> std::result::Result<Self::Value, E> {
                Ok(SkipStr)
            }
            fn visit_string<E: serde::de::Error>(self, _: String) -> std::result::Result<Self::Value, E> {
                Ok(SkipStr)
            }
        }
        deserializer.deserialize_str(SkipStrVisitor)
    }
}

fn deserialize_bounded_selection<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct BoundedSelectionVisitor;
    impl<'de> serde::de::Visitor<'de> for BoundedSelectionVisitor {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "a sequence of selection item IDs")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error> {
            let cap = seq.size_hint().unwrap_or(0).min(MAX_WIRE_SELECTION_IDS);
            let mut out = Vec::with_capacity(cap);
            while out.len() < MAX_WIRE_SELECTION_IDS {
                let Some(id) = seq.next_element::<String>()? else {
                    return Ok(out);
                };
                out.push(id);
            }
            while seq.next_element::<SkipStr>()?.is_some() {}
            Ok(out)
        }
    }
    deserializer.deserialize_seq(BoundedSelectionVisitor)
}

fn deserialize_bounded_live<'de, D>(deserializer: D) -> std::result::Result<Vec<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct BoundedLiveVisitor;
    impl<'de> serde::de::Visitor<'de> for BoundedLiveVisitor {
        type Value = Vec<u8>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "a byte sequence of at most {} bytes", crate::MAX_LIVE_PRESENCE_BYTES)
        }
        fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> std::result::Result<Self::Value, E> {
            if v.len() > crate::MAX_LIVE_PRESENCE_BYTES {
                return Err(E::custom("live payload exceeds limit"));
            }
            Ok(v.to_vec())
        }
        fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> std::result::Result<Self::Value, E> {
            if v.len() > crate::MAX_LIVE_PRESENCE_BYTES {
                return Err(E::custom("live payload exceeds limit"));
            }
            Ok(v)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error> {
            if let Some(hint) = seq.size_hint()
                && hint > crate::MAX_LIVE_PRESENCE_BYTES
            {
                return Err(serde::de::Error::custom("live payload exceeds limit"));
            }
            let cap = seq.size_hint().unwrap_or(0).min(crate::MAX_LIVE_PRESENCE_BYTES);
            let mut out = Vec::with_capacity(cap);
            while let Some(b) = seq.next_element::<u8>()? {
                if out.len() >= crate::MAX_LIVE_PRESENCE_BYTES {
                    return Err(serde::de::Error::custom("live payload exceeds limit"));
                }
                out.push(b);
            }
            Ok(out)
        }
    }
    deserializer.deserialize_seq(BoundedLiveVisitor)
}

/// Unreliable live-drag datagrams: newest value wins and nothing is stored.
/// No item ids travel here; the receiver resolves them from presence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveFrame {
    pub kind: u8,
    pub board: u16,
    pub seq: u16,
}

pub const LIVE_MAX: usize = 26;

impl LiveFrame {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let kind = bytes.first()? & 0x0f;
        let values = match kind {
            1 | 3 => 2,
            4 => 4,
            2 => 5,
            5 => 4,
            6 => 3,
            7 => 2,
            8 => 0,
            _ => return None,
        };
        if bytes[0] >> 4 != 1 || bytes.len() != 6 + values * 4 {
            return None;
        }
        let finite = bytes[6..]
            .chunks_exact(4)
            .all(|v| f32::from_le_bytes([v[0], v[1], v[2], v[3]]).is_finite());
        finite.then(|| Self {
            kind,
            board: u16::from_le_bytes([bytes[1], bytes[2]]),
            seq: u16::from_le_bytes([bytes[4], bytes[5]]),
        })
    }
}

/// Frozen v1 wire representation of [`Presence`] (exact fields of `Ctrl::Presence`, index 4).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WirePresence {
    pub user: UserInfo,
    pub cursor: Option<[f64; 2]>,
    pub drag_rect: Option<[f64; 4]>,
    #[serde(deserialize_with = "deserialize_bounded_selection")]
    pub selection: Vec<String>,
    pub viewport: [f64; 4],
}

impl From<&Presence> for WirePresence {
    fn from(p: &Presence) -> Self {
        Self {
            user: p.user.clone(),
            cursor: p.cursor,
            drag_rect: p.drag_rect,
            selection: p.selection.clone(),
            viewport: p.viewport,
        }
    }
}

impl WirePresence {
    pub fn into_presence(self, live: Vec<u8>) -> Presence {
        Presence {
            user: self.user,
            cursor: self.cursor,
            drag_rect: self.drag_rect,
            selection: self.selection,
            viewport: self.viewport,
            live,
        }
    }
}

/// Control stream: one ordered uni stream per direction per connection.
#[derive(Debug, Serialize, Deserialize)]
pub enum Ctrl {
    /// First message; sent again when this node joins or leaves a board.
    Hello {
        user: UserInfo,
        tags: Vec<[u8; 16]>,
    },
    Join {
        board: String,
        version: Vec<u8>,
    },
    Leave {
        board: String,
    },
    Doc {
        board: String,
        bytes: Vec<u8>,
    },
    Presence {
        board: String,
        presence: WirePresence,
    },
    Have {
        board: String,
        hashes: Vec<String>,
    },
    /// Opaque access-control message. It may travel before a peer is admitted
    /// to the board; the app decides what it means.
    Access {
        board: String,
        bytes: Vec<u8>,
    },
    /// A member device's complete mesh list for a board (replaces the previous
    /// one). Sent only to peers whose `Hello` carried the mesh capability tag.
    /// A list naming the recipient itself withdraws the sender's list (sent when
    /// the recipient stops being one, e.g. a guest promoted to member).
    /// Variants 0-7 are frozen.
    Peers {
        board: String,
        nodes: Vec<PeerEntry>,
    },
    /// Signed keep record (`SignedKeep`) forwarded between confirmed peers.
    /// Sent only to peers whose `Hello` carried `CAP_KEEP`. Postcard index 8.
    Keep {
        board: String,
        bytes: Vec<u8>,
    },
    /// Presence with an ephemeral live-edit preview / draft payload.
    /// Sent only to peers whose `Hello` carried `CAP_PRESENCE_LIVE`. Postcard index 9.
    PresenceLive {
        board: String,
        presence: WirePresence,
        #[serde(deserialize_with = "deserialize_bounded_live")]
        live: Vec<u8>,
    },
    /// Comments document handshake, sent only to peers advertising `CAP_SHARE2`.
    CommentsJoin { board: String, version: Vec<u8> },
    /// Comments document update, sent only to confirmed `CAP_SHARE2` peers.
    CommentsDoc { board: String, bytes: Vec<u8> },
    /// WebRTC upgrade signalling, sent only to peers whose `Hello` carried an RTC capability tag.
    /// Postcard index 12; never grants access.
    Rtc(RtcEnvelope),
}

macro_rules! bounded_string {
    ($name:ident, $max:expr) => {
        fn $name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
            struct BoundedStrVisitor;
            impl<'de> serde::de::Visitor<'de> for BoundedStrVisitor {
                type Value = String;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(f, "a string of at most {} bytes", $max)
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<String, E> {
                    if v.len() > $max {
                        return Err(E::custom("rtc string exceeds limit"));
                    }
                    Ok(v.to_owned())
                }
            }
            deserializer.deserialize_str(BoundedStrVisitor)
        }
    };
}

bounded_string!(rtc_board, MAX_RTC_BOARD);
bounded_string!(rtc_sdp, MAX_RTC_SDP);
bounded_string!(rtc_candidate, MAX_RTC_CANDIDATE);
bounded_string!(rtc_mid, MAX_RTC_MID);
bounded_string!(rtc_reason, MAX_RTC_REASON);

/// `Abort` reasons used by the upgrade state machine. A peer may send any bounded string.
pub const RTC_ABORT_NOT_ELIGIBLE: &str = "not-eligible";

/// Private `Ctrl::Rtc` record: one signalling message of one upgrade attempt. Its `Debug` output
/// never prints SDP, candidates or the nonce.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtcEnvelope {
    pub version: u8,
    #[serde(deserialize_with = "rtc_board")]
    pub board: String,
    pub nonce: [u8; 16],
    pub msg: RtcMsg,
}

/// Signalling payload. `Offer` names the board (envelope) and nonce; there is no end-of-candidates message.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RtcMsg {
    Offer {
        #[serde(deserialize_with = "rtc_sdp")]
        sdp: String,
    },
    Answer {
        #[serde(deserialize_with = "rtc_sdp")]
        sdp: String,
    },
    Ice {
        #[serde(deserialize_with = "rtc_candidate")]
        candidate: String,
        #[serde(deserialize_with = "rtc_mid")]
        mid: String,
        index: u16,
    },
    Abort {
        #[serde(deserialize_with = "rtc_reason")]
        reason: String,
    },
}

impl RtcMsg {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Offer { .. } => "offer",
            Self::Answer { .. } => "answer",
            Self::Ice { .. } => "ice",
            Self::Abort { .. } => "abort",
        }
    }
}

impl std::fmt::Debug for RtcMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RtcMsg::{}", self.kind())
    }
}

impl std::fmt::Debug for RtcEnvelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RtcEnvelope {{ version: {}, msg: {:?} }}", self.version, self.msg)
    }
}

/// First frame of a blob request (bi stream, client → server).
#[derive(Debug, Serialize, Deserialize)]
pub struct BlobReq {
    pub board: String,
    pub hash: String,
    pub offset: u64,
}

/// Server answer; `Ok` is followed by the raw bytes `offset..total`.
#[derive(Debug, Serialize, Deserialize)]
pub enum BlobResp {
    Ok { total: u64, offset: u64 },
    Missing,
}

pub async fn write<T: Serialize>(w: &mut SendStream, msg: &T) -> Result<()> {
    let body = postcard::to_stdvec(msg)?;
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(&body).await?;
    Ok(())
}

async fn read_body(r: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len);
    if n > MAX_FRAME {
        bail!("frame too large ({n} bytes)");
    }
    let mut body = vec![0; n as usize];
    r.read_exact(&mut body).await?;
    Ok(body)
}

pub async fn read<T: DeserializeOwned>(r: &mut RecvStream) -> Result<T> {
    Ok(postcard::from_bytes(&read_body(r).await?)?)
}

trait FrameRead {
    async fn read_bytes(&mut self, buf: &mut [u8]) -> Result<()>;
}

impl FrameRead for RecvStream {
    async fn read_bytes(&mut self, buf: &mut [u8]) -> Result<()> {
        self.read_exact(buf).await?;
        Ok(())
    }
}

/// Decode a canonical postcard LEB128 `u32` enum discriminant from `r`, consuming at most
/// `min(frame_len, 5)` bytes. Rejects non-canonical multi-byte encodings (e.g. `[0x84, 0x00]`),
/// varints overflowing `u32`, or truncated varints.
async fn read_canonical_varint_u32<R: FrameRead>(r: &mut R, frame_len: u32) -> Result<(u32, [u8; 5], usize)> {
    let mut buf = [0u8; 5];
    let mut len = 0usize;
    let mut value: u32 = 0;
    let mut shift: u32 = 0;
    let max_bytes = (frame_len as usize).min(5);
    while len < max_bytes {
        let mut byte = [0u8; 1];
        r.read_bytes(&mut byte).await?;
        let b = byte[0];
        buf[len] = b;
        len += 1;
        if len == 5 && b > 0x0f {
            bail!("control frame tag overflows u32");
        }
        value |= u32::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            if len > 1 && b == 0 {
                bail!("non-canonical control frame tag encoding");
            }
            return Ok((value, buf, len));
        }
        shift += 7;
    }
    bail!("truncated or oversized control frame tag varint")
}

/// Discard `remaining` bytes from `r` using a small fixed-cap buffer (at most [`DRAIN_BUF_LEN`]).
async fn drain_bytes<R: FrameRead>(r: &mut R, mut remaining: usize) -> Result<()> {
    let mut scratch = vec![0u8; remaining.min(DRAIN_BUF_LEN)];
    while remaining > 0 {
        let take = remaining.min(scratch.len());
        r.read_bytes(&mut scratch[..take]).await?;
        remaining -= take;
    }
    Ok(())
}

async fn read_ctrl_or_skip_from<R: FrameRead>(r: &mut R) -> Result<Option<Ctrl>> {
    let mut len = [0u8; 4];
    r.read_bytes(&mut len).await?;
    let n = u32::from_be_bytes(len);
    if n > MAX_FRAME {
        bail!("frame too large ({n} bytes)");
    }
    if n == 0 {
        return Ok(None);
    }
    let (tag, tag_bytes, tag_len) = read_canonical_varint_u32(r, n).await?;
    let rem = (n as usize) - tag_len;
    let limit = max_ctrl_frame(tag);
    if tag > CTRL_TAG_RTC {
        if n > limit {
            bail!("unknown control frame (tag {tag}) too large ({n} bytes > {limit})");
        }
        drain_bytes(r, rem).await?;
        return Ok(None);
    }
    if n > limit {
        if tag == CTRL_TAG_PRESENCE {
            // Shipped v1 peers do not cap `WirePresence::selection`: drain and skip oversized
            // presence frames (up to MAX_FRAME) with a bounded buffer so document sync stays open.
            drain_bytes(r, rem).await?;
            return Ok(None);
        }
        bail!("control frame (tag {tag}) too large ({n} bytes > {limit})");
    }
    let mut body = vec![0; n as usize];
    body[..tag_len].copy_from_slice(&tag_bytes[..tag_len]);
    if rem > 0 {
        r.read_bytes(&mut body[tag_len..]).await?;
    }
    Ok(postcard::from_bytes(&body).ok())
}

/// Like [`read`], but decodes the canonical postcard discriminant and enforces per-variant bounds
/// before buffering the body. Oversized v1 `Ctrl::Presence` frames (up to `MAX_FRAME`), bounded
/// unknown future variants, and undecodable frames are drained/skipped as `Ok(None)` without
/// closing the stream.
pub async fn read_ctrl_or_skip(r: &mut RecvStream) -> Result<Option<Ctrl>> {
    read_ctrl_or_skip_from(r).await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockReader {
        data: Vec<u8>,
        pos: usize,
    }

    impl MockReader {
        fn new(data: Vec<u8>) -> Self {
            Self { data, pos: 0 }
        }
    }

    impl FrameRead for MockReader {
        async fn read_bytes(&mut self, buf: &mut [u8]) -> Result<()> {
            let end = self.pos.checked_add(buf.len()).ok_or_else(|| anyhow::anyhow!("overflow"))?;
            if end > self.data.len() {
                bail!("unexpected eof");
            }
            buf.copy_from_slice(&self.data[self.pos..end]);
            self.pos = end;
            Ok(())
        }
    }

    fn framed(body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn frame(kind: u8, values: usize) -> Vec<u8> {
        let mut out = vec![0x10 | kind, 7, 0, 1, 2, 0];
        for _ in 0..values {
            out.extend(1.5f32.to_le_bytes());
        }
        out
    }

    #[test]
    fn live_frames_accept_only_the_exact_shapes() {
        for (kind, values, size) in [(1, 2, 14), (2, 5, 26), (3, 2, 14), (4, 4, 22), (5, 4, 22), (6, 3, 18), (7, 2, 14), (8, 0, 6)] {
            let bytes = frame(kind, values);
            assert_eq!(bytes.len(), size);
            assert_eq!(LiveFrame::parse(&bytes), Some(LiveFrame { kind, board: 7, seq: u16::from_le_bytes([bytes[4], bytes[5]]) }));
            assert!(LiveFrame::parse(&bytes[..size - 1]).is_none());
        }
        let mut wrong_version = frame(1, 2);
        wrong_version[0] = 0x21;
        assert!(LiveFrame::parse(&wrong_version).is_none());
        assert!(LiveFrame::parse(&frame(9, 0)).is_none());
        let mut not_a_number = frame(1, 2);
        not_a_number[6..10].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(LiveFrame::parse(&not_a_number).is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_frames_are_capped_before_allocation_and_over_cap_fields_are_skipped() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let rtc = |msg| Ctrl::Rtc(RtcEnvelope { version: RTC_VERSION, board: "b1".into(), nonce: [7; 16], msg });
            let follow = framed(&postcard::to_stdvec(&Ctrl::Leave { board: "after".into() }).unwrap());
            assert_eq!(max_ctrl_frame(CTRL_TAG_RTC), MAX_RTC_FRAME);

            // Every variant round-trips at its field limits, and a following frame still decodes.
            let at_limit = [
                RtcMsg::Offer { sdp: "s".repeat(MAX_RTC_SDP) },
                RtcMsg::Answer { sdp: "s".repeat(MAX_RTC_SDP) },
                RtcMsg::Ice { candidate: "c".repeat(MAX_RTC_CANDIDATE), mid: "m".repeat(MAX_RTC_MID), index: u16::MAX },
                RtcMsg::Abort { reason: "r".repeat(MAX_RTC_REASON) },
            ];
            for msg in at_limit {
                let body = postcard::to_stdvec(&rtc(msg.clone())).unwrap();
                assert!(body.len() as u32 <= MAX_RTC_FRAME, "limits fit the 64 KiB frame");
                let mut stream = framed(&body);
                stream.extend_from_slice(&follow);
                let mut reader = MockReader::new(stream);
                let Some(Ctrl::Rtc(env)) = read_ctrl_or_skip_from(&mut reader).await.unwrap() else { panic!("expected Rtc") };
                assert_eq!((env.version, env.board.as_str(), env.nonce, env.msg), (RTC_VERSION, "b1", [7; 16], msg));
                assert!(matches!(read_ctrl_or_skip_from(&mut reader).await.unwrap(), Some(Ctrl::Leave { .. })));
            }

            // A field over its cap (inside the frame cap) is dropped without ending the stream.
            let over = [
                RtcMsg::Offer { sdp: "s".repeat(MAX_RTC_SDP + 1) },
                RtcMsg::Ice { candidate: "c".repeat(MAX_RTC_CANDIDATE + 1), mid: "0".into(), index: 0 },
                RtcMsg::Ice { candidate: "c".into(), mid: "m".repeat(MAX_RTC_MID + 1), index: 0 },
                RtcMsg::Abort { reason: "r".repeat(MAX_RTC_REASON + 1) },
            ];
            for msg in over {
                let mut stream = framed(&postcard::to_stdvec(&rtc(msg)).unwrap());
                stream.extend_from_slice(&follow);
                let mut reader = MockReader::new(stream);
                assert!(read_ctrl_or_skip_from(&mut reader).await.unwrap().is_none());
                assert!(matches!(read_ctrl_or_skip_from(&mut reader).await.unwrap(), Some(Ctrl::Leave { .. })));
            }
            let long_board = Ctrl::Rtc(RtcEnvelope {
                version: RTC_VERSION,
                board: "b".repeat(MAX_RTC_BOARD + 1),
                nonce: [0; 16],
                msg: RtcMsg::Abort { reason: "x".into() },
            });
            let mut reader = MockReader::new(framed(&postcard::to_stdvec(&long_board).unwrap()));
            assert!(read_ctrl_or_skip_from(&mut reader).await.unwrap().is_none());

            // A frame over 64 KiB fails right after the tag, before any body is read or allocated.
            let mut raw = (MAX_RTC_FRAME + 1).to_be_bytes().to_vec();
            raw.push(CTRL_TAG_RTC as u8);
            let mut reader = MockReader::new(raw);
            assert!(read_ctrl_or_skip_from(&mut reader).await.is_err());
            assert_eq!(reader.pos, 5);

            // Truncated bodies are undecodable records: skipped, not fatal.
            let mut body = postcard::to_stdvec(&rtc(RtcMsg::Abort { reason: "x".into() })).unwrap();
            body.truncate(body.len() - 3);
            let mut stream = framed(&body);
            stream.extend_from_slice(&follow);
            let mut reader = MockReader::new(stream);
            assert!(read_ctrl_or_skip_from(&mut reader).await.unwrap().is_none());
            assert!(matches!(read_ctrl_or_skip_from(&mut reader).await.unwrap(), Some(Ctrl::Leave { .. })));
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn presence_frame_bounds_reject_before_buffering_while_doc_keeps_large_limit() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            // PresenceLive claiming 10 MiB: rejected after reading only 4-byte length + 1-byte tag.
            let mut oversized_live = (10 * 1024 * 1024u32).to_be_bytes().to_vec();
            oversized_live.push(CTRL_TAG_PRESENCE_LIVE as u8);
            let mut reader = MockReader::new(oversized_live);
            assert!(read_ctrl_or_skip_from(&mut reader).await.is_err());
            assert_eq!(reader.pos, 5, "must fail before buffering body");

            // Non-canonical multi-byte varint encodings of known tags (e.g. [0x84, 0x00] for Presence,
            // [0x89, 0x00] for PresenceLive, [0x83, 0x00] for Doc) are rejected before buffering.
            for bad_tag in [&[0x84u8, 0x00][..], &[0x89, 0x00], &[0x83, 0x00], &[0x84, 0x80, 0x00]] {
                let mut raw = (10 * 1024 * 1024u32).to_be_bytes().to_vec();
                raw.extend_from_slice(bad_tag);
                let mut reader = MockReader::new(raw);
                assert!(read_ctrl_or_skip_from(&mut reader).await.is_err(), "non-canonical tag {bad_tag:x?} must fail");
                assert_eq!(reader.pos, 4 + bad_tag.len(), "must fail immediately after tag varint");
            }

            // Known non-Doc control variants get MAX_CTRL_FRAME, not MAX_FRAME.
            for tag in [CTRL_TAG_HELLO, CTRL_TAG_JOIN, CTRL_TAG_HAVE, CTRL_TAG_ACCESS, CTRL_TAG_PEERS, CTRL_TAG_KEEP] {
                let mut raw = (MAX_CTRL_FRAME + 1).to_be_bytes().to_vec();
                raw.push(tag as u8);
                let mut reader = MockReader::new(raw);
                assert!(read_ctrl_or_skip_from(&mut reader).await.is_err(), "oversized tag {tag} must fail");
                assert_eq!(reader.pos, 5, "must fail before buffering body for tag {tag}");
            }

            // Unknown future variant within MAX_UNKNOWN_CTRL_FRAME is drained and skipped; next frame decodes.
            // Both single-byte (13) and canonical multi-byte (128 = [0x80, 0x01]) unknown tags work.
            for unk_tag in [&[13u8][..], &[0x80, 0x01]] {
                let mut stream = Vec::new();
                let mut unk_body = unk_tag.to_vec();
                unk_body.extend(std::iter::repeat_n(0xCCu8, 128));
                stream.extend_from_slice(&framed(&unk_body));
                let follow = Ctrl::Leave { board: "after-unk".into() };
                stream.extend_from_slice(&framed(&postcard::to_stdvec(&follow).unwrap()));
                let mut reader = MockReader::new(stream);
                assert!(read_ctrl_or_skip_from(&mut reader).await.unwrap().is_none());
                let next = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
                assert!(matches!(next, Ctrl::Leave { board } if board == "after-unk"));
            }

            // Oversized unknown variant (> MAX_UNKNOWN_CTRL_FRAME) is rejected before draining.
            let mut big_unk = (MAX_UNKNOWN_CTRL_FRAME + 1).to_be_bytes().to_vec();
            big_unk.push(13);
            let mut reader = MockReader::new(big_unk);
            assert!(read_ctrl_or_skip_from(&mut reader).await.is_err());
            assert_eq!(reader.pos, 5, "oversized unknown tag must fail before draining");

            // Oversized v1 Ctrl::Presence (> MAX_PRESENCE_FRAME, <= MAX_FRAME) is drained and skipped
            // WITHOUT closing the stream, so subsequent Ctrl::Doc sync frames still decode cleanly.
            let huge_v1_presence = Ctrl::Presence {
                board: "b1".into(),
                presence: WirePresence {
                    user: UserInfo { user_id: "u".into(), name: "Legacy".into(), color: [1, 2, 3] },
                    cursor: Some([1.0, 2.0]),
                    drag_rect: None,
                    selection: (0..8_000).map(|i| format!("item-{i:05}")).collect(),
                    viewport: [0.0, 0.0, 800.0, 600.0],
                },
            };
            let huge_v1_body = postcard::to_stdvec(&huge_v1_presence).unwrap();
            assert!(huge_v1_body.len() as u32 > MAX_PRESENCE_FRAME);
            let follow_doc = Ctrl::Doc { board: "b1".into(), bytes: b"sync-still-alive".to_vec() };
            let mut stream = framed(&huge_v1_body);
            stream.extend_from_slice(&framed(&postcard::to_stdvec(&follow_doc).unwrap()));
            let mut reader = MockReader::new(stream);
            assert!(
                read_ctrl_or_skip_from(&mut reader).await.unwrap().is_none(),
                "oversized v1 presence must be drained and skipped, not error"
            );
            let next = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
            assert!(matches!(next, Ctrl::Doc { board, bytes } if board == "b1" && bytes == b"sync-still-alive"));

            // Absolute MAX_FRAME limit still rejects frames > 64 MiB after reading 4 bytes.
            let abs_over = (MAX_FRAME + 1).to_be_bytes().to_vec();
            let mut reader = MockReader::new(abs_over);
            assert!(read_ctrl_or_skip_from(&mut reader).await.is_err());
            assert_eq!(reader.pos, 4);

            // WirePresence::selection within MAX_PRESENCE_FRAME with > 256 IDs keeps the first 256
            // and drains the tail without failing or corrupting trailing fields (viewport / live).
            let large_sel: Vec<String> = (0..500).map(|i| format!("s{i}")).collect();
            let v1_within_cap = Ctrl::Presence {
                board: "b1".into(),
                presence: WirePresence {
                    user: UserInfo { user_id: "u".into(), name: "V1".into(), color: [9, 8, 7] },
                    cursor: Some([3.0, 4.0]),
                    drag_rect: None,
                    selection: large_sel.clone(),
                    viewport: [10.0, 20.0, 300.0, 400.0],
                },
            };
            let body = postcard::to_stdvec(&v1_within_cap).unwrap();
            assert!((body.len() as u32) <= MAX_PRESENCE_FRAME);
            let mut reader = MockReader::new(framed(&body));
            let decoded = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
            match decoded {
                Ctrl::Presence { presence, .. } => {
                    assert_eq!(presence.selection.len(), MAX_WIRE_SELECTION_IDS);
                    assert_eq!(presence.selection[0], "s0");
                    assert_eq!(presence.selection[MAX_WIRE_SELECTION_IDS - 1], "s255");
                    assert_eq!(presence.viewport, [10.0, 20.0, 300.0, 400.0]);
                }
                other => panic!("expected Presence, got {other:?}"),
            }

            // Same bounded selection decode on Ctrl::PresenceLive preserves trailing `live` bytes.
            let v2_large_sel = Ctrl::PresenceLive {
                board: "b1".into(),
                presence: WirePresence {
                    user: UserInfo { user_id: "u".into(), name: "V2".into(), color: [1, 2, 3] },
                    cursor: None,
                    drag_rect: None,
                    selection: large_sel,
                    viewport: [1.0, 2.0, 3.0, 4.0],
                },
                live: vec![1, 9, 42],
            };
            let mut reader = MockReader::new(framed(&postcard::to_stdvec(&v2_large_sel).unwrap()));
            let decoded = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
            match decoded {
                Ctrl::PresenceLive { presence, live, .. } => {
                    assert_eq!(presence.selection.len(), MAX_WIRE_SELECTION_IDS);
                    assert_eq!(presence.viewport, [1.0, 2.0, 3.0, 4.0]);
                    assert_eq!(live, vec![1, 9, 42]);
                }
                other => panic!("expected PresenceLive, got {other:?}"),
            }

            // Doc frame larger than MAX_PRESENCE_LIVE_FRAME still decodes cleanly.
            let big_doc = Ctrl::Doc { board: "b1".into(), bytes: vec![0xAB; MAX_PRESENCE_LIVE_FRAME as usize + 1024] };
            let raw = framed(&postcard::to_stdvec(&big_doc).unwrap());
            let mut reader = MockReader::new(raw);
            let decoded = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
            assert!(matches!(decoded, Ctrl::Doc { bytes, .. } if bytes.len() == MAX_PRESENCE_LIVE_FRAME as usize + 1024));

            // PresenceLive within frame cap but with live.len() > MAX_LIVE_PRESENCE_BYTES is rejected during decode.
            let presence = WirePresence {
                user: UserInfo { user_id: "u".into(), name: "A".into(), color: [1, 2, 3] },
                cursor: None,
                drag_rect: None,
                selection: Vec::new(),
                viewport: [0.0; 4],
            };
            let over_live = Ctrl::PresenceLive {
                board: "b1".into(),
                presence: presence.clone(),
                live: vec![0x55; crate::MAX_LIVE_PRESENCE_BYTES + 1],
            };
            let over_body = postcard::to_stdvec(&over_live).unwrap();
            assert!((over_body.len() as u32) <= MAX_PRESENCE_LIVE_FRAME);
            assert!(postcard::from_bytes::<Ctrl>(&over_body).is_err(), "decoder must reject oversized live field");
            let mut reader = MockReader::new(framed(&over_body));
            assert!(read_ctrl_or_skip_from(&mut reader).await.unwrap().is_none(), "oversized live skipped without queuing");

            // PresenceLive at exact MAX_LIVE_PRESENCE_BYTES decodes cleanly.
            let exact_live = Ctrl::PresenceLive {
                board: "b1".into(),
                presence,
                live: vec![0x42; crate::MAX_LIVE_PRESENCE_BYTES],
            };
            let exact_body = postcard::to_stdvec(&exact_live).unwrap();
            let mut reader = MockReader::new(framed(&exact_body));
            let ok = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
            assert!(matches!(ok, Ctrl::PresenceLive { live, .. } if live.len() == crate::MAX_LIVE_PRESENCE_BYTES));
            // CommentsDoc larger than MAX_CTRL_FRAME (4 MiB) still decodes cleanly up to MAX_FRAME (64 MiB).
            assert_eq!(max_ctrl_frame(CTRL_TAG_COMMENTS_JOIN), MAX_CTRL_FRAME);
            assert_eq!(max_ctrl_frame(CTRL_TAG_COMMENTS_DOC), MAX_FRAME);
            let big_comments = Ctrl::CommentsDoc {
                board: "b1".into(),
                bytes: vec![0xCD; MAX_CTRL_FRAME as usize + 1024],
            };
            let raw = framed(&postcard::to_stdvec(&big_comments).unwrap());
            let mut reader = MockReader::new(raw);
            let decoded = read_ctrl_or_skip_from(&mut reader).await.unwrap().unwrap();
            assert!(matches!(decoded, Ctrl::CommentsDoc { bytes, .. } if bytes.len() == MAX_CTRL_FRAME as usize + 1024));

            // Oversized CommentsJoin (> MAX_CTRL_FRAME) is rejected immediately after the variant tag.
            let mut over_cjoin = ((MAX_CTRL_FRAME + 1) as u32).to_be_bytes().to_vec();
            over_cjoin.push(CTRL_TAG_COMMENTS_JOIN as u8);
            let mut reader = MockReader::new(over_cjoin);
            assert!(read_ctrl_or_skip_from(&mut reader).await.is_err());
            assert_eq!(reader.pos, 5);
        });
    }
}
