//! Windows Explorer shell thumbnail provider (`IThumbnailProvider` + `IInitializeWithStream`)
//! for MiRef board bundles (`.mir`) and PureRef boards (`.pur`, 2.x JPEG/PNG header thumbnail or
//! the first PNG of a 1.x file).

use std::io::{Cursor, Read, Seek, SeekFrom};

/// Fixed COM CLSID for the MiRef Windows thumbnail handler:
/// `{B7D9E3A4-4C81-4E2F-9A63-5D1F82C4E710}`.
pub const CLSID_STR: &str = "{B7D9E3A4-4C81-4E2F-9A63-5D1F82C4E710}";

const MAX_THUMBNAIL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;

/// Extract `thumbnail.png` bytes from a seekable ZIP bundle without loading the whole archive.
fn extract_thumbnail_png<R: Read + Seek>(reader: R) -> Option<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(reader).ok()?;
    let name = if archive.file_names().any(|n| n == "thumbnail.png") {
        "thumbnail.png"
    } else {
        "thumbnail.jpg"
    };
    let entry = archive.by_name(name).ok()?;
    if entry.size() == 0 || entry.size() > MAX_THUMBNAIL_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    entry.take(MAX_THUMBNAIL_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_THUMBNAIL_BYTES {
        return None;
    }
    Some(bytes)
}

/// Thumbnail bytes (PNG or JPEG) of a `.mir` ZIP bundle or a `.pur` board, sniffed from the
/// stream. A `.pur` is read only up to `MAX_THUMBNAIL_BYTES` from its start.
fn extract_stream_thumbnail<R: Read + Seek>(mut reader: R) -> Option<Vec<u8>> {
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    reader.seek(SeekFrom::Start(0)).ok()?;
    if magic == *b"PK\x03\x04" {
        return extract_thumbnail_png(reader);
    }
    let mut prefix = Vec::new();
    reader.take(MAX_THUMBNAIL_BYTES).read_to_end(&mut prefix).ok()?;
    ref_pur::extract_thumbnail_from_prefix(&prefix)
}

/// Decode a PNG or JPEG into RGBA8 pixels and proportionally downscale to fit within
/// `max_side x max_side`.
fn decode_and_fit_rgba(bytes: &[u8], max_side: u32) -> Option<(u32, u32, Vec<u8>)> {
    if max_side == 0 {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        // Header dimensions first: a tiny crafted JPEG must not allocate its full frame.
        let (w, h) = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Jpeg)
            .into_dimensions()
            .ok()?;
        if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION {
            return None;
        }
        let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
        if (img.width(), img.height()) != (w, h) {
            return None;
        }
        return Some(fit_rgba(w, h, img.to_rgba8().into_raw(), max_side));
    }
    decode_png_fit(bytes, max_side)
}

fn fit_rgba(w: u32, h: u32, rgba: Vec<u8>, max_side: u32) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_side {
        return (w, h, rgba);
    }
    let scale = f64::from(max_side) / f64::from(longest);
    let dst_w = ((f64::from(w) * scale).round() as u32).clamp(1, max_side);
    let dst_h = ((f64::from(h) * scale).round() as u32).clamp(1, max_side);
    (dst_w, dst_h, resize_rgba(&rgba, w, h, dst_w, dst_h))
}

fn decode_png_fit(png_bytes: &[u8], max_side: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let header = reader.info();
    if header.width == 0 || header.height == 0 || header.width > MAX_DIMENSION || header.height > MAX_DIMENSION {
        return None;
    }
    let mut raw = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut raw).ok()?;
    if info.width == 0 || info.height == 0 || info.width > MAX_DIMENSION || info.height > MAX_DIMENSION {
        return None;
    }
    let src = &raw[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => src.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in src.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in src.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in src {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };
    Some(fit_rgba(info.width, info.height, rgba, max_side))
}

fn resize_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dw * dh * 4) as usize];
    let sx_ratio = f64::from(sw) / f64::from(dw);
    let sy_ratio = f64::from(sh) / f64::from(dh);
    for dy in 0..dh {
        let y0 = (f64::from(dy) * sy_ratio).floor() as u32;
        let y1 = (((f64::from(dy + 1) * sy_ratio).ceil() as u32).max(y0 + 1)).min(sh);
        for dx in 0..dw {
            let x0 = (f64::from(dx) * sx_ratio).floor() as u32;
            let x1 = (((f64::from(dx + 1) * sx_ratio).ceil() as u32).max(x0 + 1)).min(sw);
            let (mut r, mut g, mut b, mut a, mut count) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                let row = (sy * sw * 4) as usize;
                for sx in x0..x1 {
                    let i = row + (sx * 4) as usize;
                    r += u64::from(src[i]);
                    g += u64::from(src[i + 1]);
                    b += u64::from(src[i + 2]);
                    a += u64::from(src[i + 3]);
                    count += 1;
                }
            }
            let out = ((dy * dw + dx) * 4) as usize;
            let half = count / 2;
            dst[out] = ((r + half) / count) as u8;
            dst[out + 1] = ((g + half) / count) as u8;
            dst[out + 2] = ((b + half) / count) as u8;
            dst[out + 3] = ((a + half) / count) as u8;
        }
    }
    dst
}

#[cfg(windows)]
mod win_com {
    use super::{decode_and_fit_rgba, extract_stream_thumbnail};
    use std::ffi::c_void;
    use std::io::{self, Read, Seek, SeekFrom};
    use std::ptr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_OUTOFMEMORY,
        E_POINTER, ERROR_ALREADY_INITIALIZED, S_FALSE, S_OK,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
        HBITMAP,
    };
    use windows::Win32::System::Com::{
        IClassFactory, IClassFactory_Impl, IStream, STREAM_SEEK_CUR, STREAM_SEEK_END,
        STREAM_SEEK_SET,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IInitializeWithStream, IInitializeWithStream_Impl,
    };
    use windows::Win32::UI::Shell::{
        IThumbnailProvider, IThumbnailProvider_Impl, WTS_ALPHATYPE, WTSAT_ARGB,
    };
    use windows_core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

    /// `{B7D9E3A4-4C81-4E2F-9A63-5D1F82C4E710}`
    const CLSID_MIREF_THUMBNAIL_PROVIDER: GUID =
        GUID::from_u128(0xb7d9e3a4_4c81_4e2f_9a63_5d1f82c4e710);

    static OBJECT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static LOCK_COUNT: AtomicUsize = AtomicUsize::new(0);

    struct ComStream(IStream);

    impl Read for ComStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let want = buf.len().min(u32::MAX as usize) as u32;
            let mut read = 0u32;
            let hr = unsafe { self.0.Read(buf.as_mut_ptr().cast(), want, Some(&mut read)) };
            if hr.is_err() {
                return Err(io::Error::from_raw_os_error(hr.0));
            }
            Ok(read as usize)
        }
    }

    impl Seek for ComStream {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let (origin, offset) = match pos {
                SeekFrom::Start(n) => (STREAM_SEEK_SET, i64::try_from(n).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))?),
                SeekFrom::Current(n) => (STREAM_SEEK_CUR, n),
                SeekFrom::End(n) => (STREAM_SEEK_END, n),
            };
            let mut new_pos = 0u64;
            unsafe { self.0.Seek(offset, origin, Some(&mut new_pos)) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            Ok(new_pos)
        }
    }

    #[implement(IInitializeWithStream, IThumbnailProvider)]
    struct ThumbnailProvider {
        png: Mutex<Option<Vec<u8>>>,
    }

    impl ThumbnailProvider {
        fn new() -> Self {
            OBJECT_COUNT.fetch_add(1, Ordering::Relaxed);
            Self { png: Mutex::new(None) }
        }
    }

    impl Drop for ThumbnailProvider {
        fn drop(&mut self) {
            OBJECT_COUNT.fetch_sub(1, Ordering::Release);
        }
    }

    impl IInitializeWithStream_Impl for ThumbnailProvider_Impl {
        fn Initialize(&self, pstream: Ref<'_, IStream>, _grfmode: u32) -> Result<()> {
            let mut slot = self.png.lock().map_err(|_| Error::from(E_FAIL))?;
            if slot.is_some() {
                return Err(Error::from(ERROR_ALREADY_INITIALIZED));
            }
            let stream = pstream.ok()?.clone();
            let png = extract_stream_thumbnail(ComStream(stream)).ok_or_else(|| Error::from(E_FAIL))?;
            *slot = Some(png);
            Ok(())
        }
    }

    impl IThumbnailProvider_Impl for ThumbnailProvider_Impl {
        fn GetThumbnail(&self, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> Result<()> {
            if phbmp.is_null() || pdwalpha.is_null() {
                return Err(Error::from(E_POINTER));
            }
            unsafe {
                *phbmp = HBITMAP::default();
                *pdwalpha = WTSAT_ARGB;
            }
            if cx == 0 {
                return Err(Error::from(E_INVALIDARG));
            }
            let slot = self.png.lock().map_err(|_| Error::from(E_FAIL))?;
            let png_bytes = slot.as_deref().ok_or_else(|| Error::from(E_FAIL))?;
            let (w, h, rgba) = decode_and_fit_rgba(png_bytes, cx).ok_or_else(|| Error::from(E_FAIL))?;
            let hbmp = create_premultiplied_dib(w, h, &rgba)?;
            unsafe {
                *phbmp = hbmp;
                *pdwalpha = WTSAT_ARGB;
            }
            Ok(())
        }
    }

    fn create_premultiplied_dib(width: u32, height: u32, rgba: &[u8]) -> Result<HBITMAP> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative height creates a top-down DIB matching PNG scanline order.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let hbmp = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }?;
        if bits.is_null() {
            unsafe { let _ = DeleteObject(hbmp.into()); }
            return Err(Error::from(E_OUTOFMEMORY));
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), (width * height * 4) as usize) };
        for (src_px, dst_px) in rgba.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            let a = u16::from(src_px[3]);
            dst_px[0] = ((u16::from(src_px[2]) * a + 127) / 255) as u8; // B
            dst_px[1] = ((u16::from(src_px[1]) * a + 127) / 255) as u8; // G
            dst_px[2] = ((u16::from(src_px[0]) * a + 127) / 255) as u8; // R
            dst_px[3] = src_px[3];                                       // A
        }
        Ok(hbmp)
    }

    #[implement(IClassFactory)]
    struct ClassFactory;

    impl ClassFactory {
        fn new() -> Self {
            OBJECT_COUNT.fetch_add(1, Ordering::Relaxed);
            Self
        }
    }

    impl Drop for ClassFactory {
        fn drop(&mut self) {
            OBJECT_COUNT.fetch_sub(1, Ordering::Release);
        }
    }

    impl IClassFactory_Impl for ClassFactory_Impl {
        fn CreateInstance(
            &self,
            punkouter: Ref<'_, IUnknown>,
            riid: *const GUID,
            ppvobject: *mut *mut c_void,
        ) -> Result<()> {
            if ppvobject.is_null() || riid.is_null() {
                return Err(Error::from(E_POINTER));
            }
            unsafe { *ppvobject = ptr::null_mut(); }
            if punkouter.is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }
            let provider: IUnknown = ThumbnailProvider::new().into();
            unsafe { provider.query(riid, ppvobject) }.ok()
        }

        fn LockServer(&self, flock: BOOL) -> Result<()> {
            if flock.as_bool() {
                LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
            } else {
                LOCK_COUNT.fetch_sub(1, Ordering::Release);
            }
            Ok(())
        }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        if ppv.is_null() || rclsid.is_null() || riid.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = ptr::null_mut(); }
        if unsafe { *rclsid } != CLSID_MIREF_THUMBNAIL_PROVIDER {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IUnknown = ClassFactory::new().into();
        unsafe { factory.query(riid, ppv) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        if OBJECT_COUNT.load(Ordering::Acquire) == 0 && LOCK_COUNT.load(Ordering::Acquire) == 0 {
            S_OK
        } else {
            S_FALSE
        }
    }
}

#[cfg(windows)]
pub use win_com::{DllCanUnloadNow, DllGetClassObject};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let data = rgba.repeat((w * h) as usize);
        writer.write_image_data(&data).unwrap();
        drop(writer);
        out
    }

    #[test]
    fn oversized_dimensions_are_rejected_from_the_header() {
        assert!(decode_and_fit_rgba(&make_png(MAX_DIMENSION + 1, 1, [1, 2, 3, 255]), 256).is_none());
        let mut jpeg = Vec::new();
        image::RgbImage::from_pixel(MAX_DIMENSION + 1, 2, image::Rgb([9, 9, 9]))
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        assert!(decode_and_fit_rgba(&jpeg, 256).is_none());
        let mut small = Vec::new();
        image::RgbImage::from_pixel(8, 8, image::Rgb([9, 9, 9]))
            .write_to(&mut Cursor::new(&mut small), image::ImageFormat::Jpeg)
            .unwrap();
        assert_eq!(decode_and_fit_rgba(&small, 256).map(|(w, h, _)| (w, h)), Some((8, 8)));
    }

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            for (name, bytes) in entries {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn extracts_and_fits_thumbnail_from_zip() {
        let png = make_png(400, 200, [200, 100, 50, 255]);
        let bundle = make_zip(&[("manifest.json", b"{}"), ("thumbnail.png", &png)]);
        let extracted = extract_thumbnail_png(Cursor::new(bundle)).expect("thumbnail.png");
        let (w, h, pixels) = decode_and_fit_rgba(&extracted, 128).expect("scaled");
        assert_eq!((w, h), (128, 64));
        assert_eq!(pixels.len(), (128 * 64 * 4) as usize);
        assert_eq!(&pixels[..4], &[200, 100, 50, 255]);

        // Does not upscale when requested size exceeds source dimensions.
        let (w2, h2, _) = decode_and_fit_rgba(&extracted, 512).expect("unscaled");
        assert_eq!((w2, h2), (400, 200));
    }

    fn make_jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbImage::from_pixel(w, h, image::Rgb([10, 200, 30]))
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    #[test]
    fn pur_header_jpeg_and_png_decode_and_stream_sniffs_kind() {
        let board = ref_pur::PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let jpeg = make_jpeg(300, 100);
        let pur = ref_pur::write_v2_bytes_with_thumbnail(&board, &[], Some(&jpeg)).unwrap();
        let got = extract_stream_thumbnail(Cursor::new(pur)).expect("pur jpeg thumbnail");
        assert_eq!(got, jpeg);
        let (w, h, px) = decode_and_fit_rgba(&got, 150).expect("jpeg decodes");
        assert_eq!((w, h), (150, 50));
        assert!(px[1] > 150 && px[0] < 60, "green-ish pixel, got {:?}", &px[..4]);

        let png = make_png(40, 20, [1, 2, 3, 255]);
        let pur = ref_pur::write_v2_bytes_with_thumbnail(&board, &[], Some(&png)).unwrap();
        let got = extract_stream_thumbnail(Cursor::new(pur)).expect("pur png thumbnail");
        assert_eq!(decode_and_fit_rgba(&got, 64).unwrap().0, 40);

        // `.mir` bundles go through the same entry point.
        let bundle = make_zip(&[("thumbnail.png", &png)]);
        assert_eq!(extract_stream_thumbnail(Cursor::new(bundle)).unwrap(), png);
    }

    #[test]
    fn missing_thumbnail_returns_none() {
        let bundle = make_zip(&[("manifest.json", b"{}")]);
        assert!(extract_thumbnail_png(Cursor::new(bundle)).is_none());
    }
}
