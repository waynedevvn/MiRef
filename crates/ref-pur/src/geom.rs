//! Affine maths, Qt stream helpers, and the item ↔ `PurImage` conversion.

use anyhow::{Context, Result, bail};

/// Qt-style affine: (u, v) → (a·u + c·v + tx, b·u + d·v + ty)
/// (QTransform m11=a, m12=b, m21=c, m22=d, dx=tx, dy=ty).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aff {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Aff {
    pub const ID: Aff = Aff {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };
    pub fn translate(x: f64, y: f64) -> Aff {
        Aff {
            tx: x,
            ty: y,
            ..Aff::ID
        }
    }
    pub fn apply(&self, u: f64, v: f64) -> (f64, f64) {
        (
            self.a * u + self.c * v + self.tx,
            self.b * u + self.d * v + self.ty,
        )
    }
    /// `outer ∘ self`: apply `self` first.
    pub fn then(&self, o: &Aff) -> Aff {
        let s = self;
        Aff {
            a: o.a * s.a + o.c * s.b,
            b: o.b * s.a + o.d * s.b,
            c: o.a * s.c + o.c * s.d,
            d: o.b * s.c + o.d * s.d,
            tx: o.a * s.tx + o.c * s.ty + o.tx,
            ty: o.b * s.tx + o.d * s.ty + o.ty,
        }
    }
    pub fn inverse(&self) -> Option<Aff> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-300 {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Aff {
            a,
            b,
            c,
            d,
            tx: -(a * self.tx + c * self.ty),
            ty: -(b * self.tx + d * self.ty),
        })
    }
    /// R(rot)·diag(sx, sy) plus translation.
    pub fn from_parts(sx: f64, sy: f64, rot_deg: f64, tx: f64, ty: f64) -> Aff {
        let (s, c) = rot_deg.to_radians().sin_cos();
        Aff {
            a: sx * c,
            b: sx * s,
            c: -sy * s,
            d: sy * c,
            tx,
            ty,
        }
    }
    /// Inverse of [`Aff::from_parts`]: (sx, sy, rotation°, skewed).
    /// A mirror is reported on x (negative sx) whenever the determinant is negative.
    pub fn parts(&self) -> (f64, f64, f64, bool) {
        let det = self.a * self.d - self.b * self.c;
        let (th, sx) = if det >= 0.0 {
            (self.b.atan2(self.a), self.a.hypot(self.b))
        } else {
            ((-self.b).atan2(-self.a), -self.a.hypot(self.b))
        };
        let (s, c) = th.sin_cos();
        let sy = -self.c * s + self.d * c;
        let scale = self.a.abs() + self.b.abs() + self.c.abs() + self.d.abs();
        let skew = (self.c + sy * s).abs() + (self.d - sy * c).abs() > 1e-9 * scale.max(1.0);
        let mut deg = th.to_degrees();
        if deg.abs() < 1e-9 {
            deg = 0.0;
        }
        if deg <= -180.0 {
            deg += 360.0;
        }
        (sx, sy, deg, skew)
    }
}

/// Image placement in a common form: `pix` maps source pixels to world,
/// `crop` is the visible pixel rectangle (x0, y0, x1, y1).
pub struct Placement {
    pub pix: Aff,
    pub crop: [f64; 4],
    pub w: f64,
    pub h: f64,
}

pub struct Placed {
    pub x: f64,
    pub y: f64,
    pub sx: f64,
    pub sy: f64,
    pub rot: f64,
    pub crop: Option<[f32; 4]>,
    pub skew: bool,
}

impl Placement {
    pub fn to_placed(&self) -> Placed {
        let (sx, sy, rot, skew) = self.pix.parts();
        let [x0, y0, x1, y1] = self.crop;
        let (cw, ch) = (x1 - x0, y1 - y0);
        let (cx, cy) = self.pix.apply((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (bw, bh) = (cw * sx.abs(), ch * sy.abs());
        let full = x0.abs() < 0.5
            && y0.abs() < 0.5
            && (x1 - self.w).abs() < 0.5
            && (y1 - self.h).abs() < 0.5;
        let crop = (!full).then(|| {
            [
                (x0 / self.w) as f32,
                (y0 / self.h) as f32,
                (cw / self.w) as f32,
                (ch / self.h) as f32,
            ]
        });
        Placed {
            x: cx - bw / 2.0,
            y: cy - bh / 2.0,
            sx,
            sy,
            rot,
            crop,
            skew,
        }
    }

    pub fn from_image(i: &crate::PurImage, w: f64, h: f64) -> Placement {
        let c = i.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]).map(f64::from);
        let crop = [c[0] * w, c[1] * h, (c[0] + c[2]) * w, (c[1] + c[3]) * h];
        let (cw, ch) = (crop[2] - crop[0], crop[3] - crop[1]);
        let center = (
            i.x + cw * i.scale_x.abs() / 2.0,
            i.y + ch * i.scale_y.abs() / 2.0,
        );
        let l = Aff::from_parts(i.scale_x, i.scale_y, i.rotation, 0.0, 0.0);
        let (lx, ly) = l.apply((crop[0] + crop[2]) / 2.0, (crop[1] + crop[3]) / 2.0);
        Placement {
            pix: Aff {
                tx: center.0 - lx,
                ty: center.1 - ly,
                ..l
            },
            crop,
            w,
            h,
        }
    }
}

// ---- QDataStream (big-endian) readers ----

pub fn u16_at(d: &[u8], p: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(slice(d, p, 2)?.try_into()?))
}
pub fn u32_at(d: &[u8], p: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(slice(d, p, 4)?.try_into()?))
}
pub fn u64_at(d: &[u8], p: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(slice(d, p, 8)?.try_into()?))
}
pub fn f64_at(d: &[u8], p: usize) -> Result<f64> {
    Ok(f64::from_be_bytes(slice(d, p, 8)?.try_into()?))
}
pub fn slice(d: &[u8], p: usize, n: usize) -> Result<&[u8]> {
    match d.get(p..p.saturating_add(n)) {
        Some(s) => Ok(s),
        None => bail!("truncated stream: need {n} bytes at {p}, have {}", d.len()),
    }
}
/// [`qstring`] for header fields that are short by construction (version, app name, checksum):
/// refuses a long declared length instead of decoding it.
pub fn short_qstring(d: &[u8], p: usize) -> Result<(String, usize)> {
    let n = u32_at(d, p)?;
    if n != u32::MAX && n > 256 {
        bail!("header QString length {n} at {p} is implausible");
    }
    qstring(d, p)
}
/// QString: u32 byte length (0xffffffff = null) + UTF-16BE. Returns (text, next offset).
pub fn qstring(d: &[u8], p: usize) -> Result<(String, usize)> {
    let n = u32_at(d, p)?;
    if n == u32::MAX {
        return Ok((String::new(), p + 4));
    }
    let n = n as usize;
    if !n.is_multiple_of(2) || n > d.len() {
        bail!("bad QString length {n} at {p}");
    }
    let units: Vec<u16> = slice(d, p + 4, n)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect();
    Ok((String::from_utf16_lossy(&units), p + 4 + n))
}
pub fn put_qstring(out: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    out.extend_from_slice(&((units.len() * 2) as u32).to_be_bytes());
    for u in units {
        out.extend_from_slice(&u.to_be_bytes());
    }
}

/// End of a PNG that starts at `p`, walking chunk lengths up to IEND.
pub fn png_len(d: &[u8], p: usize) -> Result<usize> {
    if slice(d, p, 8)? != b"\x89PNG\r\n\x1a\n" {
        bail!("no PNG signature at {p}");
    }
    let mut q = p.checked_add(8).context("PNG offset overflow")?;
    loop {
        let len = usize::try_from(u32_at(d, q)?).context("PNG chunk length overflow")?;
        let kind = slice(d, q.checked_add(4).context("PNG offset overflow")?, 4)?;
        let end = q
            .checked_add(12)
            .and_then(|e| e.checked_add(len))
            .context("PNG chunk length overflow")?;
        if end > d.len() {
            bail!("PNG chunk at {q} runs past the end");
        }
        if kind == b"IEND" {
            return Ok(end - p);
        }
        q = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_len_survives_hostile_chunk_lengths() {
        let mut d = b"\x89PNG\r\n\x1a\n".to_vec();
        d.extend_from_slice(&(u32::MAX - 11).to_be_bytes());
        d.extend_from_slice(b"IEND");
        d.extend_from_slice(&[0; 16]);
        assert!(png_len(&d, 0).is_err());
        assert!(png_len(&d, usize::MAX - 3).is_err());
        let mut ok = b"\x89PNG\r\n\x1a\n".to_vec();
        ok.extend_from_slice(&0u32.to_be_bytes());
        ok.extend_from_slice(b"IEND");
        ok.extend_from_slice(&[0; 4]);
        assert_eq!(png_len(&ok, 0).unwrap(), 20);
    }
    #[test]
    fn short_qstring_rejects_long_lengths() {
        let mut d = 300u32.to_be_bytes().to_vec();
        d.extend_from_slice(&[0; 300]);
        assert!(short_qstring(&d, 0).is_err());
        assert!(qstring(&d, 0).is_ok());
    }
    #[test]
    fn parts_roundtrip() {
        for (sx, sy, r) in [
            (2.0, 2.0, 30.0),
            (-0.5, 0.75, 0.0),
            (3.0, 1.0, -90.0),
            (-1.0, 2.0, 135.0),
            (1.0, 1.0, 180.0),
        ] {
            let (a, b, c, _) = Aff::from_parts(sx, sy, r, 0.0, 0.0).parts();
            assert!(
                (a - sx).abs() < 1e-9 && (b - sy).abs() < 1e-9 && (c - r).abs() < 1e-9,
                "{sx} {sy} {r} -> {a} {b} {c}"
            );
        }
        let skew = Aff { c: 0.5, ..Aff::ID };
        assert!(skew.parts().3);
    }
    #[test]
    fn inverse_and_then() {
        let m = Aff::from_parts(2.0, -3.0, 40.0, 5.0, 7.0);
        let i = m.inverse().unwrap();
        let (x, y) = m.then(&i).apply(3.0, 4.0);
        assert!((x - 3.0).abs() < 1e-9 && (y - 4.0).abs() < 1e-9);
    }
}
