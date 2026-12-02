//! Bounded native decoders shared by desktop previews (`ref-canvas`), CPU export (`ref-core`)
//! and `.pur` export. Never built for `wasm32`, where the browser decodes.

use anyhow::{Context, Result, ensure};
use std::sync::{Arc, OnceLock};

/// Rasterize an SVG at its intrinsic viewport (see [`crate::probe`]), scaled down so neither
/// side exceeds `max_side`. Inert: no scripts, no file or network references (only embedded
/// `data:` images). Returns straight (non-premultiplied) RGBA.
pub fn svg_rgba(bytes: &[u8], max_side: u32) -> Result<image::RgbaImage> {
    use resvg::{tiny_skia, usvg};
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let probed = crate::probe::probe(bytes).filter(|p| p.mime == "image/svg+xml").context("not an SVG")?;
    let mut opt = usvg::Options {
        resources_dir: None,
        fontdb: FONTS
            .get_or_init(|| {
                let mut db = usvg::fontdb::Database::new();
                db.load_system_fonts();
                Arc::new(db)
            })
            .clone(),
        ..Default::default()
    };
    // The default string resolver reads any absolute path from disk: refuse every external href.
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let tree = usvg::Tree::from_data(bytes, &opt).context("invalid SVG")?;
    let (w, h) = (probed.width as f32, probed.height as f32);
    let fit = (max_side as f32 / w.max(h)).min(1.0);
    let (pw, ph) = (((w * fit).round() as u32).max(1), ((h * fit).round() as u32).max(1));
    ensure!(u64::from(pw) * u64::from(ph) <= 256 << 20, "SVG raster too large");
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).context("SVG raster allocation")?;
    let size = tree.size();
    let transform =
        tiny_skia::Transform::from_scale(pw as f32 / size.width(), ph as f32 / size.height());
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let mut out = image::RgbaImage::new(pw, ph);
    for (dst, src) in out.pixels_mut().zip(pixmap.pixels()) {
        let c = src.demultiply();
        *dst = image::Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    Ok(out)
}

/// Largest decoded AVIF frame (pixels): 256 MiB of RGBA8, like the other desktop decoders.
const AVIF_MAX_PIXELS: u64 = 64 << 20;

/// Decode the primary image of an AVIF with pure-Rust `avif-parse` + `rav1d` (no assembly),
/// apply its `irot`/`imir` once (via [`crate::probe`]) and scale down so neither side exceeds
/// `max_side`. Returns straight RGBA8. Image sequences give their primary still.
pub fn avif_rgba(bytes: &[u8], max_side: u32) -> Result<image::RgbaImage> {
    let probed = crate::probe::probe(bytes).filter(|p| p.mime == "image/avif").context("not an AVIF")?;
    ensure!(u64::from(probed.width) * u64::from(probed.height) <= AVIF_MAX_PIXELS, "AVIF too large");
    // Both crates assert on hostile input in places (debug asserts, slice bounds): a bad file
    // must end as an error for this item, never take the app down.
    let rgba = std::panic::catch_unwind(|| -> Result<image::RgbaImage> {
        let data = avif_parse::read_avif(&mut std::io::Cursor::new(bytes)).context("invalid AVIF")?;
        let color = av1::decode(&data.primary_item).context("AV1 color decode")?;
        let mut rgba = color.to_rgba();
        if let Some(alpha) = data.alpha_item.as_deref() {
            let alpha = av1::decode(alpha).context("AV1 alpha decode")?;
            ensure!((alpha.w, alpha.h) == (color.w, color.h), "AVIF alpha size differs");
            alpha.write_alpha(&mut rgba, data.premultiplied_alpha);
        }
        Ok(rgba)
    })
    .map_err(|_| anyhow::anyhow!("invalid AVIF"))??;
    let mut img = image::DynamicImage::ImageRgba8(rgba);
    let orientation = image::metadata::Orientation::from_exif(probed.orientation)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    img.apply_orientation(orientation);
    let side = max_side.max(1);
    if img.width() > side || img.height() > side {
        img = img.resize(side, side, image::imageops::FilterType::Triangle);
    }
    Ok(img.into_rgba8())
}

/// Decode any supported still (SVG, AVIF or an `image` crate format) upright, for CPU export.
pub fn upright_any(bytes: &[u8], max_side: u32) -> Result<image::DynamicImage> {
    match crate::probe::probe(bytes).map(|p| p.mime) {
        Some("image/svg+xml") => svg_rgba(bytes, max_side).map(Into::into),
        Some("image/avif") => avif_rgba(bytes, max_side).map(Into::into),
        _ => crate::probe::decode_upright(bytes),
    }
}

/// Thin safe wrapper over the `rav1d` C ABI (`dav1d_*`): one still frame per call.
mod av1 {
    use anyhow::{Result, bail, ensure};
    use rav1d::include::dav1d::data::Dav1dData;
    use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
    use rav1d::include::dav1d::headers::{
        DAV1D_MC_BT709, DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL, DAV1D_MC_IDENTITY, DAV1D_PIXEL_LAYOUT_I400,
        DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
    };
    use rav1d::include::dav1d::picture::Dav1dPicture;
    use rav1d::src::lib as d;
    use std::ptr::NonNull;

    const EAGAIN: i32 = -(libc::EAGAIN as i32);

    /// One decoded plane set, copied out of `rav1d`'s buffers.
    pub struct Frame {
        pub w: u32,
        pub h: u32,
        bpc: u32,
        /// (x, y) chroma subsampling shifts; `None` = monochrome.
        sub: Option<(u32, u32)>,
        full_range: bool,
        matrix: u32,
        /// Y, U, V samples widened to u16.
        planes: [Vec<u16>; 3],
    }

    struct Ctx(Option<Dav1dContext>);
    impl Drop for Ctx {
        fn drop(&mut self) {
            // SAFETY: the context came from `dav1d_open` and is closed once.
            unsafe { d::dav1d_close(NonNull::new(&mut self.0)) };
        }
    }
    struct Pic(Dav1dPicture);
    impl Drop for Pic {
        fn drop(&mut self) {
            // SAFETY: an owned (possibly default/empty) picture; unref is a no-op when empty.
            unsafe { d::dav1d_picture_unref(NonNull::new(&mut self.0)) };
        }
    }
    struct Data(Dav1dData);
    impl Drop for Data {
        fn drop(&mut self) {
            // SAFETY: data from `dav1d_data_create`; unref of consumed (empty) data is a no-op.
            unsafe { d::dav1d_data_unref(NonNull::new(&mut self.0)) };
        }
    }

    pub fn decode(obu: &[u8]) -> Result<Frame> {
        ensure!(!obu.is_empty(), "empty AV1 item");
        let mut settings = std::mem::MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: `dav1d_default_settings` fully initializes the struct it is given.
        let mut settings = unsafe {
            d::dav1d_default_settings(NonNull::new(settings.as_mut_ptr()).unwrap());
            settings.assume_init()
        };
        // One thread: a still needs no frame threads, and a panic in a rav1d worker thread would
        // escape the caller's `catch_unwind` (and could poison the context it drops).
        settings.n_threads = 1;
        settings.max_frame_delay = 1;
        settings.frame_size_limit = super::AVIF_MAX_PIXELS as u32;
        let mut ctx = Ctx(None);
        // SAFETY: valid out pointer and settings.
        let r = unsafe { d::dav1d_open(NonNull::new(&mut ctx.0), NonNull::new(&mut settings)) };
        ensure!(r.0 == 0 && ctx.0.is_some(), "rav1d open failed ({})", r.0);
        let c = ctx.0;

        let mut data = Data(Dav1dData::default());
        // SAFETY: `data` is writable; the returned buffer has `obu.len()` bytes.
        let buf = unsafe { d::dav1d_data_create(NonNull::new(&mut data.0), obu.len()) };
        ensure!(!buf.is_null(), "rav1d data alloc failed");
        // SAFETY: `buf` points to `obu.len()` writable bytes owned by `data`.
        unsafe { std::ptr::copy_nonoverlapping(obu.as_ptr(), buf, obu.len()) };

        let mut pic = Pic(Dav1dPicture::default());
        for _ in 0..256 {
            if data.0.sz > 0 {
                // SAFETY: open context and valid data.
                let r = unsafe { d::dav1d_send_data(c, NonNull::new(&mut data.0)) };
                if r.0 < 0 && r.0 != EAGAIN {
                    bail!("rav1d send failed ({})", r.0);
                }
            }
            // SAFETY: open context; `pic` is empty and writable.
            let r = unsafe { d::dav1d_get_picture(c, NonNull::new(&mut pic.0)) };
            if r.0 == 0 {
                return copy_out(&pic.0);
            }
            if r.0 != EAGAIN {
                bail!("rav1d decode failed ({})", r.0);
            }
        }
        bail!("AV1 item produced no picture")
    }

    fn copy_out(p: &Dav1dPicture) -> Result<Frame> {
        let (w, h) = (p.p.w, p.p.h);
        ensure!(w > 0 && h > 0, "empty AV1 picture");
        let (w, h, bpc) = (w as u32, h as u32, p.p.bpc as u32);
        ensure!(matches!(bpc, 8 | 10 | 12), "unsupported AV1 bit depth {bpc}");
        let sub = match p.p.layout {
            DAV1D_PIXEL_LAYOUT_I400 => None,
            DAV1D_PIXEL_LAYOUT_I420 => Some((1, 1)),
            DAV1D_PIXEL_LAYOUT_I422 => Some((1, 0)),
            _ => Some((0, 0)),
        };
        // SAFETY: a returned picture carries its sequence header.
        let seq = p.seq_hdr.map(|s| unsafe { s.as_ref() });
        let (full_range, matrix) = seq.map_or((false, 2), |s| (s.color_range != 0, s.mtrx));
        let read = |plane: usize, pw: u32, ph: u32| -> Result<Vec<u16>> {
            let ptr = p.data[plane].ok_or_else(|| anyhow::anyhow!("missing AV1 plane"))?.as_ptr() as *const u8;
            let stride = p.stride[plane.min(1)];
            let mut out = Vec::with_capacity(pw as usize * ph as usize);
            for y in 0..ph as isize {
                // SAFETY: rows of `pw` samples at `stride` bytes lie inside the picture buffer.
                let row = unsafe { ptr.offset(y * stride) };
                if bpc == 8 {
                    let row = unsafe { std::slice::from_raw_parts(row, pw as usize) };
                    out.extend(row.iter().map(|&v| u16::from(v)));
                } else {
                    let row = unsafe { std::slice::from_raw_parts(row as *const u16, pw as usize) };
                    out.extend_from_slice(row);
                }
            }
            Ok(out)
        };
        let y = read(0, w, h)?;
        let (u, v) = match sub {
            Some((sx, sy)) => {
                let (cw, ch) = ((w + sx) >> sx, (h + sy) >> sy);
                (read(1, cw, ch)?, read(2, cw, ch)?)
            }
            None => (Vec::new(), Vec::new()),
        };
        Ok(Frame { w, h, bpc, sub, full_range, matrix, planes: [y, u, v] })
    }

    impl Frame {
        /// A luma-range sample (Y, or every plane of GBR) normalized to 0..=1.
        fn unit(&self, v: f32) -> f32 {
            let max = ((1u32 << self.bpc) - 1) as f32;
            let s = (1u32 << (self.bpc - 8)) as f32;
            if self.full_range { v / max } else { (v - 16.0 * s) / (219.0 * s) }
        }

        /// Raw chroma-plane samples (U, V) at a pixel.
        fn uv(&self, x: u32, y: u32, (sx, sy): (u32, u32)) -> (f32, f32) {
            let cw = (self.w + sx) >> sx;
            let i = ((y >> sy) * cw + (x >> sx)) as usize;
            (f32::from(self.planes[1][i]), f32::from(self.planes[2][i]))
        }

        /// Normalized luma (0..=1) and chroma (-0.5..=0.5) at a pixel.
        fn ycc(&self, x: u32, y: u32) -> (f32, f32, f32) {
            let max = ((1u32 << self.bpc) - 1) as f32;
            let s = (1u32 << (self.bpc - 8)) as f32;
            let ly = self.unit(f32::from(self.planes[0][(y * self.w + x) as usize]));
            let Some(sub) = self.sub else { return (ly, 0.0, 0.0) };
            let (cu, cv) = self.uv(x, y, sub);
            let mid = (1u32 << (self.bpc - 1)) as f32;
            let c = |v: f32| if self.full_range { (v - mid) / max } else { (v - mid) / (224.0 * s) };
            (ly, c(cu), c(cv))
        }

        pub fn to_rgba(&self) -> image::RgbaImage {
            let (kr, kb) = match self.matrix {
                DAV1D_MC_BT709 => (0.2126, 0.0722),
                DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL => (0.2627, 0.0593),
                _ => (0.299, 0.114),
            };
            let kg = 1.0 - kr - kb;
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            image::RgbaImage::from_fn(self.w, self.h, |x, y| {
                let (ly, u, v) = self.ycc(x, y);
                let (r, g, b) = if self.sub.is_none() {
                    (ly, ly, ly)
                } else if let (DAV1D_MC_IDENTITY, Some(sub)) = (self.matrix, self.sub) {
                    // GBR: Y carries G, U carries B, V carries R, all three on the luma range.
                    let (cb, cr) = self.uv(x, y, sub);
                    (self.unit(cr), ly, self.unit(cb))
                } else {
                    let r = ly + 2.0 * (1.0 - kr) * v;
                    let b = ly + 2.0 * (1.0 - kb) * u;
                    (r, (ly - kr * r - kb * b) / kg, b)
                };
                image::Rgba([q(r), q(g), q(b), 255])
            })
        }

        /// Use this (monochrome) frame as the alpha of `rgba`, un-premultiplying when `prem`.
        pub fn write_alpha(&self, rgba: &mut image::RgbaImage, prem: bool) {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            for (x, y, px) in rgba.enumerate_pixels_mut() {
                let a = q(self.ycc(x, y).0);
                px.0[3] = a;
                if prem {
                    for c in &mut px.0[..3] {
                        *c = if a == 0 { 0 } else { ((u32::from(*c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8 };
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn narrow_range_gbr_scales_every_plane_like_luma() {
            // 8-bit limited-range 4:4:4 identity: 16 is black, 235 white on all three planes.
            let px = |g: u16, b: u16, r: u16| Frame {
                w: 1, h: 1, bpc: 8, sub: Some((0, 0)), full_range: false, matrix: DAV1D_MC_IDENTITY,
                planes: [vec![g], vec![b], vec![r]],
            };
            assert_eq!(px(235, 16, 16).to_rgba().get_pixel(0, 0).0, [0, 255, 0, 255]);
            assert_eq!(px(16, 235, 126).to_rgba().get_pixel(0, 0).0, [128, 0, 255, 255]);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn svg_renders_at_intrinsic_size_and_ignores_files() {
        let png = std::env::temp_dir().join(format!("ref-pur-svg-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 255, 0, 255])).save(&png).unwrap();
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="6" viewBox="0 0 2 1">
            <rect width="1" height="1" fill="#ff0000"/>
            <image href="{}" x="1" width="1" height="1"/></svg>"##,
            png.display()
        );
        let img = super::svg_rgba(svg.as_bytes(), 4096);
        let _ = std::fs::remove_file(&png);
        let img = img.unwrap();
        assert_eq!(img.dimensions(), (12, 6));
        assert_eq!(img.get_pixel(1, 1).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(10, 1).0[3], 0, "external file must not load");
        assert_eq!(super::svg_rgba(svg.as_bytes(), 6).unwrap().dimensions(), (6, 3));
    }

    #[test]
    fn avif_decodes_upright_at_8_and_10_bits() {
        // 8×4 red|blue, lossless 4:4:4 8-bit, `irot` 1 (90° anticlockwise): upright 4×8, blue on top.
        let rot = include_bytes!("../tests/fixtures/red-blue-irot90.avif");
        let img = super::avif_rgba(rot, 4096).unwrap();
        assert_eq!(img.dimensions(), (4, 8));
        let near = |p: [u8; 4], q: [u8; 3]| p[3] == 255 && p[..3].iter().zip(q).all(|(a, b)| a.abs_diff(b) <= 8);
        assert!(near(img.get_pixel(2, 1).0, [0, 0, 255]), "{:?}", img.get_pixel(2, 1));
        assert!(near(img.get_pixel(2, 6).0, [255, 0, 0]), "{:?}", img.get_pixel(2, 6));
        // Same picture, 4:2:0 10-bit limited range, no rotation; bounded by `max_side`.
        let ten = include_bytes!("../tests/fixtures/red-blue-420-10bit.avif");
        let img = super::avif_rgba(ten, 4096).unwrap();
        assert_eq!(img.dimensions(), (8, 4));
        assert!(near(img.get_pixel(1, 2).0, [255, 0, 0]), "{:?}", img.get_pixel(1, 2));
        assert!(near(img.get_pixel(6, 2).0, [0, 0, 255]), "{:?}", img.get_pixel(6, 2));
        assert_eq!(super::avif_rgba(ten, 4).unwrap().dimensions(), (4, 2));
        assert!(super::avif_rgba(&ten[..ten.len() - 20], 64).is_err());
    }
}
