//! Messages on the wire: u32 big-endian length + postcard body.

use crate::mesh::PeerEntry;
use crate::{Presence, UserInfo};
use anyhow::{Result, bail};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Largest frame accepted (a whole-board doc export fits easily).
const MAX_FRAME: u32 = 64 * 1024 * 1024;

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
        presence: Presence,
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

/// Like [`read`], but a frame that was read whole and does not decode (a
/// message from a newer build) is `Ok(None)`: the caller skips it. Only an
/// I/O error or an oversized frame is an error.
pub async fn read_or_skip<T: DeserializeOwned>(r: &mut RecvStream) -> Result<Option<T>> {
    Ok(postcard::from_bytes(&read_body(r).await?).ok())
}

#[cfg(test)]
mod tests {
    use super::LiveFrame;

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
}
