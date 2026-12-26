//! Header-only media probe shared by every target (native, `cargo xwin`, `wasm32`).
//!
//! Reads the real MIME, the encoded size and the orientation of the primary image without
//! decoding pixels. `upright()` is the natural size a viewer shows: a 90°/270° turn swaps axes
//! once, a mirror alone does not. Malformed or truncated headers give `None` instead of an
//! invented size, so callers can reject them or retry on more bytes.

/// The MIME type of a kyomi picture: how MiRef keeps an added PNG. No other program knows it.
pub const KYOMI: &str = "image/x-kyomi";

/// What a header probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Sniffed MIME (`image/png`, `image/avif`, `image/heic`, `image/svg+xml`, …).
    pub mime: &'static str,
    /// Stored (encoded) width and height of the primary image, before orientation.
    pub width: u32,
    pub height: u32,
    /// EXIF-style orientation 1..=8 (1 = as stored).
    pub orientation: u8,
    /// More than one frame (animated WebP `ANIM`, GIF is handled by MIME).
    pub animated: bool,
    /// SVG only: no intrinsic size, so `width`/`height` are the CSS default viewport (300 × 150).
    pub scalable_fallback: bool,
}

impl Probe {
    /// Natural (upright) width and height.
    pub fn upright(&self) -> (u32, u32) {
        if matches!(self.orientation, 5..=8) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// Probe `bytes` (whole file or a prefix). `None` when the format is unknown or its header is
/// malformed or truncated.
pub fn probe(bytes: &[u8]) -> Option<Probe> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return bmff(bytes);
    }
    if let Some((width, height)) = kyomi::size(bytes) {
        return (width > 0 && height > 0)
            .then_some(Probe { mime: KYOMI, width, height, orientation: 1, animated: false, scalable_fallback: false });
    }
    if let Some(p) = svg(bytes) {
        return Some(p);
    }
    raster(bytes)
}

/// The `images.format` name PureRef 2.x records for a probed MIME, for formats Qt/PureRef loads.
pub fn pureref_format(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "PNG",
        "image/jpeg" => "JPG",
        "image/webp" => "WEBP",
        "image/gif" => "GIF",
        "image/bmp" => "BMP",
        "image/tiff" => "TIFF",
        "image/avif" => "AVIF",
        "image/heic" => "HEIC",
        _ => return None,
    })
}

/// The decoder of a picture, within 32768 px a side and 256 MiB. An embedded board knows the formats a browser hands
/// over (PNG, JPEG, WebP, GIF); every other build knows all of them.
pub fn decoder(bytes: &[u8]) -> image::ImageResult<Box<dyn image::ImageDecoder + '_>> {
    if let Some(dimensions) = kyomi::size(bytes) {
        return Ok(Box::new(Kyomi { file: bytes, dimensions }));
    }
    let input = std::io::Cursor::new(bytes);
    #[cfg(feature = "embed")]
    {
        use image::{ImageDecoder as _, ImageFormat as F, codecs::{gif::GifDecoder, jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder}};
        let format = image::guess_format(bytes)?;
        let mut decoder: Box<dyn image::ImageDecoder + '_> = match format {
            F::Png => Box::new(PngDecoder::new(input)?),
            F::Jpeg => Box::new(JpegDecoder::new(input)?),
            F::WebP => Box::new(WebPDecoder::new(input)?),
            F::Gif => Box::new(GifDecoder::new(input)?),
            other => return Err(image::ImageError::Unsupported(image::error::ImageFormatHint::Exact(other).into())),
        };
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(32768);
        limits.max_image_height = Some(32768);
        limits.max_alloc = Some(256 * 1024 * 1024);
        decoder.set_limits(limits)?;
        Ok(decoder)
    }
    #[cfg(not(feature = "embed"))]
    Ok(Box::new(image::ImageReader::new(input).with_guessed_format()?.into_decoder()?))
}

struct Kyomi<'a> { file: &'a [u8], dimensions: (u32, u32) }
impl image::ImageDecoder for Kyomi<'_> {
    fn dimensions(&self) -> (u32, u32) { self.dimensions }
    fn color_type(&self) -> image::ColorType { image::ColorType::Rgba8 }
    fn icc_profile(&mut self) -> image::ImageResult<Option<Vec<u8>>> { Ok(kyomi::extras(self.file).ok().and_then(|e| e.icc)) }
    fn read_image(self, buf: &mut [u8]) -> image::ImageResult<()> {
        let picture = kyomi::decode(self.file, buf.len() / 4).map_err(|e| {
            image::ImageError::Decoding(image::error::DecodingError::new(image::error::ImageFormatHint::Name("kyomi".into()), e))
        })?;
        buf.copy_from_slice(&picture.rgba);
        Ok(())
    }
    fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> image::ImageResult<()> { (*self).read_image(buf) }
}

/// Decode a picture as stored (no orientation applied). Like `image::load_from_memory`, a picture whose pixels need
/// more than the default allocation limit (512 MiB) is refused before the buffer is made.
pub fn load(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder as _;
    let decoder = decoder(bytes)?;
    image::Limits::default().reserve(decoder.total_bytes())?;
    image::DynamicImage::from_decoder(decoder)
}

/// Decode a raster with its EXIF orientation applied once (PNG re-encodes, 1.x streams).
pub fn decode_upright(bytes: &[u8]) -> anyhow::Result<image::DynamicImage> {
    use image::ImageDecoder as _;
    let mut decoder = decoder(bytes)?;
    let orientation = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// MIME of an ISO BMFF still image from its `ftyp` brands, or `None` (e.g. MP4 video).
pub fn bmff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes(bytes[..4].try_into().ok()?) as usize;
    let end = size.min(bytes.len());
    let major = &bytes[8..12];
    let compat = || bytes.get(16..end).unwrap_or_default().chunks_exact(4);
    let has = |b: &[u8]| major == b || compat().any(|c| c == b);
    if has(b"avif") || has(b"avis") {
        return Some("image/avif");
    }
    const HEIF: [&[u8; 4]; 10] = [
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
    ];
    HEIF.iter().any(|b| major == *b).then_some("image/heic")
}

fn raster(bytes: &[u8]) -> Option<Probe> {
    use image::ImageDecoder as _;
    let format = image::guess_format(bytes).ok()?;
    let mime: &'static str = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        image::ImageFormat::Bmp => "image/bmp",
        image::ImageFormat::Tiff => "image/tiff",
        image::ImageFormat::Qoi => "image/qoi",
        image::ImageFormat::Ico => return ico(bytes),
        _ => return None,
    };
    let mut decoder = decoder(bytes).ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    use image::metadata::Orientation as O;
    let orientation = match decoder.orientation().unwrap_or(O::NoTransforms) {
        O::NoTransforms => 1,
        O::FlipHorizontal => 2,
        O::Rotate180 => 3,
        O::FlipVertical => 4,
        O::Rotate90FlipH => 5,
        O::Rotate90 => 6,
        O::Rotate270FlipH => 7,
        O::Rotate270 => 8,
    };
    let animated = format == image::ImageFormat::WebP && webp_animated(bytes);
    Some(Probe { mime, width, height, orientation, animated, scalable_fallback: false })
}

/// The `ANIM` flag of a WebP `VP8X` header.
pub fn webp_animated(bytes: &[u8]) -> bool {
    bytes.len() >= 21
        && &bytes[..4] == b"RIFF"
        && &bytes[8..12] == b"WEBP"
        && &bytes[12..16] == b"VP8X"
        && bytes[20] & 0x02 != 0
}

fn ico(bytes: &[u8]) -> Option<Probe> {
    // ICONDIR + first ICONDIRENTRY; 0 means 256. Pick the largest entry.
    let count = u16::from_le_bytes(bytes.get(4..6)?.try_into().ok()?) as usize;
    let mut best = None::<(u32, u32)>;
    for i in 0..count.min(256) {
        let e = bytes.get(6 + i * 16..6 + i * 16 + 2)?;
        let w = if e[0] == 0 { 256 } else { e[0] as u32 };
        let h = if e[1] == 0 { 256 } else { e[1] as u32 };
        if best.is_none_or(|(bw, bh)| w * h > bw * bh) {
            best = Some((w, h));
        }
    }
    let (width, height) = best?;
    Some(Probe { mime: "image/x-icon", width, height, orientation: 1, animated: false, scalable_fallback: false })
}

// ------------------------------------------------------------------------------------- BMFF

/// Iterate `(type, body)` boxes; stops at the first box that does not fit.
fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let head = data.get(at..at + 8)?;
        let mut size = u32::from_be_bytes(head[..4].try_into().ok()?) as usize;
        let mut body = at + 8;
        if size == 1 {
            size = usize::try_from(u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?)).ok()?;
            body = at + 16;
        } else if size == 0 {
            size = data.len() - at;
        }
        let end = at.checked_add(size).filter(|&e| e <= data.len() && size >= body - at)?;
        let item = (&head[4..8], &data[body..end]);
        at = end;
        Some(item)
    })
}

fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// AVIF/HEIC primary item: `pitm` → `ipma` → `ispe` + `irot`/`imir`, with `meta` anywhere
/// among the top-level boxes (also after `mdat`).
fn bmff(bytes: &[u8]) -> Option<Probe> {
    let mime = bmff_image_mime(bytes)?;
    let meta = boxes(bytes).find(|(k, _)| *k == b"meta")?.1.get(4..)?;
    let pitm = boxes(meta).find(|(k, _)| *k == b"pitm").map(|(_, b)| b);
    let primary = match pitm {
        Some(b) if b.first() == Some(&0) => Some(be_u16(b, 4)? as u32),
        Some(b) => Some(be_u32(b, 4)?),
        None => None,
    };
    let iprp = boxes(meta).find(|(k, _)| *k == b"iprp")?.1;
    let ipco: Vec<(&[u8], &[u8])> = boxes(boxes(iprp).find(|(k, _)| *k == b"ipco")?.1).collect();
    // 1-based property indices associated with the primary item (all items' when no pitm).
    let mut props: Vec<usize> = Vec::new();
    for (_, ipma) in boxes(iprp).filter(|(k, _)| *k == b"ipma") {
        let version = *ipma.first()?;
        let flags = be_u32(ipma, 0)? & 0xff_ffff;
        let count = be_u32(ipma, 4)? as usize;
        let mut at = 8;
        for _ in 0..count.min(1 << 16) {
            let item = if version < 1 {
                at += 2;
                be_u16(ipma, at - 2)? as u32
            } else {
                at += 4;
                be_u32(ipma, at - 4)?
            };
            let n = *ipma.get(at)? as usize;
            at += 1;
            for _ in 0..n {
                let index = if flags & 1 != 0 {
                    at += 2;
                    (be_u16(ipma, at - 2)? & 0x7fff) as usize
                } else {
                    at += 1;
                    (ipma[at - 1] & 0x7f) as usize
                };
                if primary.is_none_or(|p| p == item) {
                    props.push(index);
                }
            }
            if primary == Some(item) {
                break;
            }
        }
    }
    let prop = |i: usize| ipco.get(i.checked_sub(1)?).copied();
    let (mut width, mut height) = (0, 0);
    // Transformative properties apply in the order `ipma` lists them (ISO/IEC 23008-12 §6.5.1;
    // MIAF fixes clap → irot → imir, older files may differ and a turn and a flip do not commute).
    let mut transform = Transform::IDENTITY;
    // Every property only when there is no `pitm` and no association at all.
    let indices: Vec<usize> =
        if primary.is_none() && props.is_empty() { (1..=ipco.len()).collect() } else { props };
    for i in indices {
        let Some((kind, body)) = prop(i) else { continue };
        match kind {
            b"ispe" if width == 0 => {
                width = be_u32(body, 4)?;
                height = be_u32(body, 8)?;
            }
            b"irot" => transform = Transform::turns_ccw(body.first()? & 3).then(transform),
            b"imir" => transform = Transform::mirror(body.first()? & 1).then(transform),
            _ => {}
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some(Probe {
        mime,
        width,
        height,
        orientation: transform.exif(),
        animated: false,
        scalable_fallback: false,
    })
}

/// A display transform of the stored image as a 2×2 matrix on centred, y-down pixel
/// coordinates (`[x', y'] = m · [x, y]`): the eight rotations and flips of the dihedral group.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Transform([[i8; 2]; 2]);

impl Transform {
    const IDENTITY: Self = Self([[1, 0], [0, 1]]);
    /// The EXIF orientations 1..=8 in order.
    const EXIF: [Self; 8] = [
        Self([[1, 0], [0, 1]]),   // 1 as stored
        Self([[-1, 0], [0, 1]]),  // 2 left-right flip
        Self([[-1, 0], [0, -1]]), // 3 180°
        Self([[1, 0], [0, -1]]),  // 4 top-bottom flip
        Self([[0, 1], [1, 0]]),   // 5 transpose
        Self([[0, -1], [1, 0]]),  // 6 90° clockwise
        Self([[0, -1], [-1, 0]]), // 7 transverse
        Self([[0, 1], [-1, 0]]),  // 8 90° anticlockwise
    ];

    /// HEIF `irot`: `n` anticlockwise quarter turns.
    fn turns_ccw(n: u8) -> Self {
        (0..n).fold(Self::IDENTITY, |t, _| Self::EXIF[7].then(t))
    }

    /// HEIF `imir`: axis 0 is the vertical axis (left-right flip), 1 the horizontal axis.
    fn mirror(axis: u8) -> Self {
        if axis == 0 { Self::EXIF[1] } else { Self::EXIF[3] }
    }

    /// `self` applied after `first`.
    fn then(self, first: Self) -> Self {
        let (a, b) = (self.0, first.0);
        let at = |r: usize, c: usize| a[r][0] * b[0][c] + a[r][1] * b[1][c];
        Self([[at(0, 0), at(0, 1)], [at(1, 0), at(1, 1)]])
    }

    fn exif(self) -> u8 {
        Self::EXIF.iter().position(|t| *t == self).map_or(1, |i| i as u8 + 1)
    }
}

// -------------------------------------------------------------------------------------- SVG

/// Root `<svg>` element of an XML document, skipping the prolog (BOM, declaration, comments,
/// doctype). Bounded to the first 64 KiB.
fn svg_root(bytes: &[u8]) -> Option<&str> {
    let head = &bytes[..bytes.len().min(64 * 1024)];
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let text = match std::str::from_utf8(head) {
        Ok(t) => t,
        Err(e) => std::str::from_utf8(&head[..e.valid_up_to()]).ok()?,
    };
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix("<?") {
            rest = &r[r.find("?>")? + 2..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            rest = &r[r.find("-->")? + 3..];
        } else if let Some(r) = rest.strip_prefix("<!") {
            // DOCTYPE, possibly with an internal subset.
            let close = match (r.find('['), r.find('>')) {
                (Some(b), Some(g)) if b < g => r[b..].find("]>").map(|i| b + i + 1)?,
                (_, g) => g?,
            };
            rest = &r[close + 1..];
        } else {
            break;
        }
    }
    let tag = rest.strip_prefix("<svg")?;
    if !tag.starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/') {
        return None;
    }
    Some(&tag[..tag.find('>')?])
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut at = 0;
    while let Some(i) = tag[at..].find(name) {
        let start = at + i;
        at = start + name.len();
        let before_ok = start == 0 || tag.as_bytes()[start - 1].is_ascii_whitespace();
        let after = tag[at..].trim_start();
        if !before_ok || !after.starts_with('=') {
            continue;
        }
        let after = after[1..].trim_start();
        let quote = after.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let body = &after[1..];
        return Some(&body[..body.find(quote)?]);
    }
    None
}

/// An absolute SVG length in CSS pixels; `None` for percentages, font-relative units or junk.
fn length(v: &str) -> Option<f64> {
    let v = v.trim();
    let split = v.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(v.len());
    let n: f64 = v[..split].trim().parse().ok()?;
    let k = match v[split..].trim() {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" | "Q" => 96.0 / 101.6,
        _ => return None,
    };
    let px = n * k;
    (px.is_finite() && px > 0.0).then_some(px)
}

/// Resolved intrinsic viewport of an SVG in CSS pixels. A `viewBox` gives the aspect ratio for
/// one missing side, or the whole size when width and height are absent.
fn svg(bytes: &[u8]) -> Option<Probe> {
    let tag = svg_root(bytes)?;
    let w = attr(tag, "width").and_then(length);
    let h = attr(tag, "height").and_then(length);
    let vb = attr(tag, "viewBox").and_then(|v| {
        let n: Vec<f64> = v
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        (n.len() == 4 && n[2] > 0.0 && n[3] > 0.0 && n[2].is_finite() && n[3].is_finite())
            .then(|| (n[2], n[3]))
    });
    let (size, fallback) = match (w, h, vb) {
        (Some(w), Some(h), _) => ((w, h), false),
        (Some(w), None, Some((vw, vh))) => ((w, w * vh / vw), false),
        (None, Some(h), Some((vw, vh))) => ((h * vw / vh, h), false),
        (None, None, Some(v)) => (v, false),
        (Some(w), None, None) => ((w, 150.0), true),
        (None, Some(h), None) => ((300.0, h), true),
        (None, None, None) => ((300.0, 150.0), true),
    };
    let dim = |v: f64| (v.round().clamp(1.0, u32::MAX as f64)) as u32;
    Some(Probe {
        mime: "image/svg+xml",
        width: dim(size.0),
        height: dim(size.1),
        orientation: 1,
        animated: false,
        scalable_fallback: fallback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 54-byte BMP header that claims 20000×20000 px (1.2 GB of pixels).
    #[cfg(not(feature = "embed"))]
    #[test]
    fn load_refuses_a_picture_too_big_for_memory() {
        let mut bmp = b"BM".to_vec();
        for v in [54u32, 0, 54, 40, 20_000, 20_000] { bmp.extend_from_slice(&v.to_le_bytes()); }
        for v in [1u16, 24] { bmp.extend_from_slice(&v.to_le_bytes()); }
        bmp.extend_from_slice(&[0; 24]);
        assert!(matches!(load(&bmp), Err(image::ImageError::Limits(_))));
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut b = ((version as u32) << 24 | flags).to_be_bytes().to_vec();
        b.extend_from_slice(body);
        bx(kind, &b)
    }
    fn ispe(w: u32, h: u32) -> Vec<u8> {
        full(b"ispe", 0, 0, &[w.to_be_bytes(), h.to_be_bytes()].concat())
    }

    /// AVIF/HEIC with a thumbnail item 2 (64×64) listed first and primary item 1 (120×80) with
    /// the `irot`/`imir` `steps` associated in that order; `meta` follows `mdat` so the probe must
    /// scan past it.
    fn heif(brand: &[u8; 4], steps: &[(&[u8; 4], u8)]) -> Vec<u8> {
        let mut props = ispe(64, 64);
        props.extend(ispe(120, 80));
        let mut assoc1 = vec![0x80 | 2];
        for (i, (kind, value)) in steps.iter().enumerate() {
            props.extend(bx(kind, &[*value]));
            assoc1.push(0x80 | (3 + i as u8));
        }
        let mut ipma = 2u32.to_be_bytes().to_vec();
        ipma.extend([0, 2, 1, 0x81]);
        ipma.extend([0, 1, assoc1.len() as u8]);
        ipma.extend(&assoc1);
        let iprp = bx(b"iprp", &[bx(b"ipco", &props), full(b"ipma", 0, 0, &ipma)].concat());
        let meta = full(b"meta", 0, 0, &[full(b"pitm", 0, 0, &1u16.to_be_bytes()), iprp].concat());
        let mut out = bx(b"ftyp", &[&brand[..], &[0, 0, 0, 0], b"mif1"].concat());
        out.extend(bx(b"mdat", &[7u8; 32]));
        out.extend(meta);
        out
    }

    #[test]
    fn bmff_primary_item_orientation_and_mime() {
        type Case<'a> = (&'a [u8; 4], &'a [(&'a [u8; 4], u8)], &'a str, (u32, u32), u8);
        let cases: [Case; 7] = [
            (b"avif", &[], "image/avif", (120, 80), 1),
            (b"heic", &[(b"irot", 1)], "image/heic", (80, 120), 8),
            (b"heic", &[(b"irot", 3)], "image/heic", (80, 120), 6),
            (b"avif", &[(b"irot", 2), (b"imir", 0)], "image/avif", (120, 80), 4),
            (b"avif", &[(b"imir", 1)], "image/avif", (120, 80), 4),
            // A turn then a flip, and the same steps the other way round: they do not commute.
            (b"avif", &[(b"irot", 1), (b"imir", 0)], "image/avif", (80, 120), 7),
            (b"heic", &[(b"imir", 0), (b"irot", 1)], "image/heic", (80, 120), 5),
        ];
        for (brand, steps, mime, upright, orientation) in cases {
            let p = probe(&heif(brand, steps)).unwrap();
            assert_eq!((p.mime, (p.width, p.height)), (mime, (120, 80)), "{steps:?}");
            assert_eq!((p.upright(), p.orientation), (upright, orientation), "{steps:?}");
        }
        // Truncated before `meta` is inconclusive, never an invented size.
        let whole = heif(b"avif", &[]);
        assert_eq!(probe(&whole[..60]), None);
        // An MP4 is not an image.
        assert_eq!(probe(&bx(b"ftyp", b"isom\0\0\0\0mp42")), None);
    }

    #[test]
    fn raster_exif_orientation_swaps_once_and_malformed_fails() {
        // 120×80 JPEG with EXIF orientation 6 (rotate 90° cw) → upright 80×120.
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&vec![128u8; 120 * 80 * 3], 120, 80, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec();
        let mut app1 = vec![0xff, 0xe1];
        app1.extend(((exif.len() + 2) as u16).to_be_bytes());
        app1.append(&mut exif);
        let oriented = [&jpeg[..2], &app1, &jpeg[2..]].concat();
        let p = probe(&oriented).unwrap();
        assert_eq!((p.mime, p.width, p.height, p.orientation, p.upright()), ("image/jpeg", 120, 80, 6, (80, 120)));
        // A truncated PNG header is rejected.
        let mut png = Vec::new();
        image::DynamicImage::new_rgba8(3, 2).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert_eq!(probe(&png).map(|p| p.upright()), Some((3, 2)));
        assert_eq!(probe(&png[..12]), None);
        assert_eq!(probe(b"not an image"), None);
    }

    #[test]
    fn webp_anim_flag() {
        let mut vp8x = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0".to_vec();
        vp8x.extend([9, 0, 0, 4, 0, 0]);
        assert!(webp_animated(&vp8x));
        vp8x[20] = 0;
        assert!(!webp_animated(&vp8x));
    }

    #[test]
    fn svg_intrinsic_viewport() {
        let cases: [(&str, (u32, u32), bool); 7] = [
            (r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"/>"#, (120, 80), false),
            (r#"<?xml version="1.0"?><!-- c --><!DOCTYPE svg><svg viewBox="0 0 40 30">"#, (40, 30), false),
            (r#"<svg width="2in" viewBox="0,0,4,1">"#, (192, 48), false),
            (r#"<svg height="72pt" viewBox="0 0 2 1">"#, (192, 96), false),
            (r#"<svg width="100%" height="50%" viewBox="0 0 10 20">"#, (10, 20), false),
            ("\u{feff}<svg>", (300, 150), true),
            (r#"<svg data-width="9" width='12px' height='8'>"#, (12, 8), false),
        ];
        for (src, size, fallback) in cases {
            let p = probe(src.as_bytes()).unwrap();
            assert_eq!((p.mime, p.upright(), p.scalable_fallback), ("image/svg+xml", size, fallback), "{src}");
        }
        assert_eq!(probe(b"<html><svg width='1' height='1'/></html>"), None);
    }
}
