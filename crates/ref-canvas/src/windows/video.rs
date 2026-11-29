//! Windows video decoding via Media Foundation (`IMFSourceReader`) with best-effort WASAPI audio.
use std::io::Read;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{GUID, HSTRING, Interface};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader,
    MF_ACCESSMODE_READ, MF_BYTESTREAM_CONTENT_TYPE, MF_BYTESTREAM_ORIGIN_NAME,
    MF_FILEFLAGS_NONE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ANY_STREAM, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFAudioFormat_Float, MFCreateAttributes,
    MFCreateFile, MFCreateMediaType, MFCreateSourceReaderFromByteStream,
    MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video, MFSTARTUP_NOSOCKET,
    MFShutdown, MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Variant::{VT_I8, VT_UI8};
use crate::types::Pixels;

/// RAII guard for COM multithreaded apartment initialization on worker threads.
pub(crate) struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    pub(crate) fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let uninit = hr == S_OK || hr == S_FALSE;
        if !uninit && hr != RPC_E_CHANGED_MODE {
            eprintln!("ref-canvas: CoInitializeEx failed: {hr:?}");
        }
        Self { uninit }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

struct MfGuard;

impl MfGuard {
    fn new() -> Result<Self, String> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
            .map_err(|e| format!("MFStartup failed: {e}"))?;
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

struct PropVariantGuard(PROPVARIANT);

impl PropVariantGuard {
    fn from_i64(val: i64) -> Self {
        Self(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_I8,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { hVal: val },
                }),
            },
        })
    }

    fn as_u64(&self) -> Option<u64> {
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            if inner.vt == VT_UI8 {
                Some(inner.Anonymous.uhVal)
            } else if inner.vt == VT_I8 {
                let v = inner.Anonymous.hVal;
                (v >= 0).then_some(v as u64)
            } else {
                None
            }
        }
    }
}

impl Drop for PropVariantGuard {
    fn drop(&mut self) {
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

/// Sniffs magic bytes so extensionless library blobs are handed to Media Foundation
/// with the right container origin name and MIME content type.
fn sniff_container(path: &Path) -> (&'static str, &'static str) {
    let mut head = [0u8; 12];
    if let Ok(mut file) = std::fs::File::open(path)
        && file.read_exact(&mut head).is_ok()
    {
        if &head[4..8] == b"ftyp" {
            return if &head[8..12] == b"qt  " {
                ("blob.mov", "video/quicktime")
            } else {
                ("blob.mp4", "video/mp4")
            };
        }
        if &head[0..4] == b"\x1a\x45\xdf\xa3" {
            return ("blob.webm", "video/webm");
        }
        if &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
            return ("blob.avi", "video/x-msvideo");
        }
        if &head[0..4] == b"\x30\x26\xb2\x75" {
            return ("blob.wmv", "video/x-ms-wmv");
        }
    }
    ("blob.mp4", "video/mp4")
}

fn open_source_reader(path: &Path) -> Result<IMFSourceReader, String> {
    let mut attrs: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut attrs, 1) }
        .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
    let attrs = attrs.ok_or("MFCreateAttributes returned null")?;
    unsafe { attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }
        .map_err(|e| format!("SetUINT32(ENABLE_VIDEO_PROCESSING) failed: {e}"))?;

    let wide_path = HSTRING::from(path);
    let (origin, content_type) = sniff_container(path);

    let byte_stream_attempt = (|| -> Result<IMFSourceReader, String> {
        let stream = unsafe {
            MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                &wide_path,
            )
        }
        .map_err(|e| format!("MFCreateFile failed: {e}"))?;
        if let Ok(bs_attrs) = stream.cast::<IMFAttributes>() {
            let _ = unsafe { bs_attrs.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &HSTRING::from(origin)) };
            let _ = unsafe { bs_attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(content_type)) };
        }
        unsafe { MFCreateSourceReaderFromByteStream(&stream, &attrs) }
            .map_err(|e| format!("MFCreateSourceReaderFromByteStream failed: {e}"))
    })();

    match byte_stream_attempt {
        Ok(reader) => Ok(reader),
        Err(first_err) => {
            unsafe { MFCreateSourceReaderFromURL(&wide_path, &attrs) }
                .map_err(|e| format!("{first_err}; URL fallback failed: {e}"))
        }
    }
}

struct VideoFormat {
    width: u32,
    height: u32,
    stride: i32,
}

fn configure_video_stream(reader: &IMFSourceReader) -> Result<VideoFormat, String> {
    let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(|e| format!("SetStreamSelection(ALL, false) failed: {e}"))?;
        reader.SetStreamSelection(video_stream, true)
            .map_err(|e| format!("SetStreamSelection(VIDEO, true) failed: {e}"))?;
        let media_type: IMFMediaType = MFCreateMediaType()
            .map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("SetGUID(MAJOR_TYPE) failed: {e}"))?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(|e| format!("SetGUID(SUBTYPE=RGB32) failed: {e}"))?;
        reader.SetCurrentMediaType(video_stream, None, &media_type)
            .map_err(|e| format!("SetCurrentMediaType(RGB32) failed: {e}"))?;
    }
    read_video_format(reader)
}

fn read_video_format(reader: &IMFSourceReader) -> Result<VideoFormat, String> {
    let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let current = unsafe { reader.GetCurrentMediaType(video_stream) }
        .map_err(|e| format!("GetCurrentMediaType failed: {e}"))?;
    let packed = unsafe { current.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map_err(|e| format!("GetUINT64(FRAME_SIZE) failed: {e}"))?;
    let width = (packed >> 32) as u32;
    let height = (packed & 0xFFFF_FFFF) as u32;
    if width == 0 || height == 0 || width > 8192 || height > 8192 || (width as u64) * (height as u64) > 33_177_600 {
        return Err(format!("Unsupported video frame size {width}x{height}"));
    }
    let stride = unsafe { current.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or((width * 4) as i32);
    Ok(VideoFormat { width, height, stride })
}

fn read_duration_seconds(reader: &IMFSourceReader) -> f64 {
    let Ok(prop) = (unsafe {
        reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
    }) else {
        return 0.0;
    };
    let guard = PropVariantGuard(prop);
    guard.as_u64().map_or(0.0, |hns| hns as f64 / 10_000_000.0)
}

fn copy_rows_to_bgra(
    scanline0: *const u8,
    pitch: isize,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let row_bytes = width * 4;
    let mut bytes = vec![0u8; row_bytes * height];
    for y in 0..height {
        // SAFETY: `scanline0` + `y * pitch` stays inside the locked MF buffer for `height` rows.
        let src = unsafe { std::slice::from_raw_parts(scanline0.offset(y as isize * pitch), row_bytes) };
        let dst = &mut bytes[y * row_bytes..(y + 1) * row_bytes];
        dst.copy_from_slice(src);
        // RGB32 is BGRX; force alpha to 255 for opaque premultiplied BGRA8.
        for px in dst.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    bytes
}

fn downscale_bgra(src: Pixels, max_w: u32, max_h: u32) -> Pixels {
    let (sw, sh) = (src.width, src.height);
    if sw <= max_w && sh <= max_h {
        return src;
    }
    let scale = (max_w as f64 / sw as f64).min(max_h as f64 / sh as f64);
    let dw = ((sw as f64 * scale).round() as u32).clamp(1, sw);
    let dh = ((sh as f64 * scale).round() as u32).clamp(1, sh);
    if dw == sw && dh == sh {
        return src;
    }
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let (sw_u, sh_u, dw_u, dh_u) = (sw as usize, sh as usize, dw as usize, dh as usize);
    for y in 0..dh_u {
        let sy0 = (y * sh_u) / dh_u;
        let sy1 = (((y + 1) * sh_u) / dh_u).max(sy0 + 1).min(sh_u);
        for x in 0..dw_u {
            let sx0 = (x * sw_u) / dw_u;
            let sx1 = (((x + 1) * sw_u) / dw_u).max(sx0 + 1).min(sw_u);
            let mut acc = [0u32; 3];
            let mut count = 0u32;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = (sy * sw_u + sx) * 4;
                    acc[0] += src.bytes[i] as u32;
                    acc[1] += src.bytes[i + 1] as u32;
                    acc[2] += src.bytes[i + 2] as u32;
                    count += 1;
                }
            }
            let o = (y * dw_u + x) * 4;
            let half = count / 2;
            out[o] = ((acc[0] + half) / count) as u8;
            out[o + 1] = ((acc[1] + half) / count) as u8;
            out[o + 2] = ((acc[2] + half) / count) as u8;
            out[o + 3] = 255;
        }
    }
    Pixels { width: dw, height: dh, bytes: out, mips: Vec::new() }
}

fn sample_to_pixels(sample: &IMFSample, fmt: &VideoFormat, max_w: u32, max_h: u32) -> Option<Pixels> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    let (w, h) = (fmt.width as usize, fmt.height as usize);
    let bytes = if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
        let mut scanline0 = std::ptr::null_mut();
        let mut pitch = 0i32;
        unsafe { buf2d.Lock2D(&mut scanline0, &mut pitch) }.ok()?;
        let valid = !scanline0.is_null() && (pitch.unsigned_abs() as usize) >= w * 4;
        let out = valid.then(|| copy_rows_to_bgra(scanline0, pitch as isize, w, h));
        let _ = unsafe { buf2d.Unlock2D() };
        out?
    } else {
        let mut ptr = std::ptr::null_mut();
        let mut current_len = 0u32;
        unsafe { buffer.Lock(&mut ptr, None, Some(&mut current_len)) }.ok()?;
        let stride_abs = fmt.stride.unsigned_abs().max(fmt.width * 4) as usize;
        let needed = stride_abs.saturating_mul(h);
        let out = if !ptr.is_null() && (current_len as usize) >= needed {
            let (scanline0, pitch) = if fmt.stride >= 0 {
                (ptr as *const u8, stride_abs as isize)
            } else {
                // Negative stride means bottom-up DIB: row 0 is at the last scanline.
                (unsafe { (ptr as *const u8).add((h - 1) * stride_abs) }, -(stride_abs as isize))
            };
            Some(copy_rows_to_bgra(scanline0, pitch, w, h))
        } else {
            None
        };
        let _ = unsafe { buffer.Unlock() };
        out?
    };
    Some(downscale_bgra(Pixels { width: fmt.width, height: fmt.height, bytes, mips: Vec::new() }, max_w, max_h))
}

/// Decodes the first video frame as a poster bitmap scaled to fit inside `side x side`.
pub fn poster(path: &Path, side: u32) -> Result<Pixels, String> {
    let _com = ComGuard::new();
    let _mf = MfGuard::new()?;
    let reader = open_source_reader(path)?;
    let mut fmt = configure_video_stream(&reader)?;
    let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let side = side.clamp(1, 4096);
    for _ in 0..32 {
        let mut flags = 0u32;
        let mut sample: Option<IMFSample> = None;
        unsafe { reader.ReadSample(video_stream, 0, None, Some(&mut flags), None, Some(&mut sample)) }
            .map_err(|e| format!("ReadSample(poster) failed: {e}"))?;
        if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0
            && let Ok(updated) = read_video_format(&reader)
        {
            fmt = updated;
        }
        if let Some(sample) = sample {
            return sample_to_pixels(&sample, &fmt, side, side)
                .ok_or_else(|| "Could not extract video poster pixels".into());
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            break;
        }
    }
    Err("Video produced no poster frame".into())
}

// ---------------------------------------------------------------------------
// Best-effort WASAPI audio sink for video playback (gracefully disabled if no audio endpoint)
// ---------------------------------------------------------------------------

struct AudioSink {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    channels: usize,
    sample_rate: u32,
    started: bool,
    pending: Vec<f32>,
}

impl AudioSink {
    fn try_new(reader: &IMFSourceReader) -> Option<Self> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
        let mix_ptr = unsafe { client.GetMixFormat() }.ok()?;
        if mix_ptr.is_null() {
            return None;
        }
        let mix: WAVEFORMATEX = unsafe { *mix_ptr };
        let channels = mix.nChannels as usize;
        let sample_rate = mix.nSamplesPerSec;
        if channels == 0 || channels > 8 || sample_rate == 0 {
            unsafe { CoTaskMemFree(Some(mix_ptr as *const _)) };
            return None;
        }
        // Request 32-bit float PCM from Media Foundation matching the WASAPI mix format.
        let audio_stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let audio_configured = unsafe {
            reader.SetStreamSelection(audio_stream, true).is_ok()
                && (|| -> windows::core::Result<()> {
                    let mt = MFCreateMediaType()?;
                    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                    mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
                    mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)?;
                    mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
                    mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
                    let block_align = (channels as u32) * 4;
                    mt.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
                    mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate * block_align)?;
                    reader.SetCurrentMediaType(audio_stream, None, &mt)?;
                    Ok(())
                })().is_ok()
        };
        if !audio_configured {
            let _ = unsafe { reader.SetStreamSelection(audio_stream, false) };
            unsafe { CoTaskMemFree(Some(mix_ptr as *const _)) };
            return None;
        }
        // 200ms shared-mode audio buffer.
        let init_res = unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, mix_ptr, None)
        };
        unsafe { CoTaskMemFree(Some(mix_ptr as *const _)) };
        if init_res.is_err() {
            let _ = unsafe { reader.SetStreamSelection(audio_stream, false) };
            return None;
        }
        let buffer_frames = unsafe { client.GetBufferSize() }.ok()?;
        let render: IAudioRenderClient = unsafe { client.GetService() }.ok()?;
        Some(Self {
            client,
            render,
            buffer_frames,
            channels,
            sample_rate,
            started: false,
            pending: Vec::new(),
        })
    }

    fn set_playing(&mut self, playing: bool) {
        if playing && !self.started {
            if unsafe { self.client.Start() }.is_ok() {
                self.started = true;
            }
        } else if !playing && self.started {
            let _ = unsafe { self.client.Stop() };
            self.started = false;
        }
    }

    fn clear(&mut self) {
        self.pending.clear();
        if self.started {
            let _ = unsafe { self.client.Stop() };
            self.started = false;
        }
        let _ = unsafe { self.client.Reset() };
    }

    fn push_sample(&mut self, sample: &IMFSample, muted: bool, volume: f64, speed: f64) {
        if muted || volume <= 0.001 {
            self.pending.clear();
            return;
        }
        let Ok(buffer) = (unsafe { sample.ConvertToContiguousBuffer() }) else { return };
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        if unsafe { buffer.Lock(&mut ptr, None, Some(&mut len)) }.is_err() {
            return;
        }
        let floats = if !ptr.is_null() && len >= 4 {
            unsafe { std::slice::from_raw_parts(ptr as *const f32, (len as usize) / 4) }
        } else {
            &[]
        };
        let gain = volume.clamp(0.0, 1.0) as f32;
        let frames_in = floats.len() / self.channels;
        if frames_in > 0 {
            if (speed - 1.0).abs() < 0.01 {
                self.pending.extend(floats.iter().map(|&s| s * gain));
            } else {
                // Simple linear resample so playback speed changes keep audio roughly in sync.
                let frames_out = ((frames_in as f64) / speed).round().max(1.0) as usize;
                for i in 0..frames_out {
                    let pos = (i as f64) * speed;
                    let idx0 = (pos.floor() as usize).min(frames_in - 1);
                    let idx1 = (idx0 + 1).min(frames_in - 1);
                    let frac = (pos - idx0 as f64) as f32;
                    for ch in 0..self.channels {
                        let a = floats[idx0 * self.channels + ch];
                        let b = floats[idx1 * self.channels + ch];
                        self.pending.push((a + (b - a) * frac) * gain);
                    }
                }
            }
            // Cap queued audio to ~0.5s so seeking/pausing never piles up memory.
            let max_floats = (self.sample_rate as usize / 2) * self.channels;
            if self.pending.len() > max_floats {
                let drop_count = self.pending.len() - max_floats;
                self.pending.drain(..drop_count);
            }
        }
        let _ = unsafe { buffer.Unlock() };
        self.flush();
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        self.set_playing(true);
        let Ok(padding) = (unsafe { self.client.GetCurrentPadding() }) else { return };
        let avail = self.buffer_frames.saturating_sub(padding) as usize;
        let queued = self.pending.len() / self.channels;
        let to_write = avail.min(queued);
        if to_write == 0 {
            return;
        }
        if let Ok(dst_ptr) = unsafe { self.render.GetBuffer(to_write as u32) } {
            let count = to_write * self.channels;
            let dst = unsafe { std::slice::from_raw_parts_mut(dst_ptr as *mut f32, count) };
            dst.copy_from_slice(&self.pending[..count]);
            self.pending.drain(..count);
            let _ = unsafe { self.render.ReleaseBuffer(to_write as u32, 0) };
        }
    }
}

impl Drop for AudioSink {
    fn drop(&mut self) {
        self.clear();
    }
}

// ---------------------------------------------------------------------------
// Live Video player (dedicated worker thread per active clip)
// ---------------------------------------------------------------------------

pub struct Progress {
    pub time: f64,
    pub duration: f64,
    pub playing: bool,
}

struct VideoState {
    playing: bool,
    looping: bool,
    muted: bool,
    volume: f64,
    speed: f64,
    pending_seek: Option<f64>,
    stopped: bool,
    time: f64,
    duration: f64,
    ended: bool,
    latest_frame: Option<Pixels>,
}

pub struct Video {
    shared: Arc<(Mutex<VideoState>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Video {
    pub fn new(path: &Path, width: f64, height: f64) -> Result<Self, String> {
        let path: PathBuf = path.to_path_buf();
        let max_w = (width.ceil() as u32).clamp(1, 4096);
        let max_h = (height.ceil() as u32).clamp(1, 4096);
        let shared = Arc::new((
            Mutex::new(VideoState {
                playing: false,
                looping: true,
                muted: true,
                volume: 1.0,
                speed: 1.0,
                pending_seek: None,
                stopped: false,
                time: 0.0,
                duration: 0.0,
                ended: false,
                latest_frame: None,
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let thread = std::thread::Builder::new()
            .name("ref-canvas-video".into())
            .spawn(move || video_thread(path, max_w, max_h, worker_shared, ready_tx))
            .map_err(|e| e.to_string())?;
        match ready_rx.recv().map_err(|e| e.to_string())? {
            Ok(()) => Ok(Self { shared, thread: Some(thread) }),
            Err(err) => {
                let _ = thread.join();
                Err(err)
            }
        }
    }

    pub fn set_playing(&mut self, playing: bool) {
        let mut st = self.shared.0.lock().unwrap();
        if st.playing != playing {
            st.playing = playing;
            if playing && st.ended {
                st.ended = false;
                st.pending_seek = Some(0.0);
            }
            self.shared.1.notify_all();
        }
    }

    pub fn set_looping(&mut self, looping: bool) {
        let mut st = self.shared.0.lock().unwrap();
        if st.looping != looping {
            st.looping = looping;
            self.shared.1.notify_all();
        }
    }

    pub fn set_audio(&mut self, muted: bool, volume: f64, speed: f64) {
        let mut st = self.shared.0.lock().unwrap();
        let rate = speed.clamp(0.25, 4.0);
        let vol = volume.clamp(0.0, 1.0);
        if st.muted != muted || (st.volume - vol).abs() > 1e-4 || (st.speed - rate).abs() > 1e-4 {
            st.muted = muted;
            st.volume = vol;
            st.speed = rate;
            self.shared.1.notify_all();
        }
    }

    pub fn seek(&mut self, seconds: f64) {
        let mut st = self.shared.0.lock().unwrap();
        let target = seconds.max(0.0);
        st.pending_seek = Some(target);
        st.time = if st.duration > 0.0 { target.min(st.duration) } else { target };
        st.ended = false;
        self.shared.1.notify_all();
    }

    pub fn frame(&self) -> Option<Pixels> {
        self.shared.0.lock().unwrap().latest_frame.take()
    }

    pub fn progress(&self) -> Progress {
        let st = self.shared.0.lock().unwrap();
        Progress {
            time: st.time,
            duration: st.duration,
            playing: st.playing && !st.ended,
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        {
            let mut st = self.shared.0.lock().unwrap();
            st.stopped = true;
        }
        self.shared.1.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn seek_reader(reader: &IMFSourceReader, seconds: f64) -> Result<(), String> {
    let hns = (seconds.max(0.0) * 10_000_000.0).round() as i64;
    let prop = PropVariantGuard::from_i64(hns);
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &prop.0) }
        .map_err(|e| format!("SetCurrentPosition failed: {e}"))
}

fn video_thread(
    path: PathBuf,
    max_w: u32,
    max_h: u32,
    shared: Arc<(Mutex<VideoState>, Condvar)>,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    let _com = ComGuard::new();
    let _mf = match MfGuard::new() {
        Ok(g) => g,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let reader = match open_source_reader(&path) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("ref-canvas: Media Foundation failed to open video {}: {err}", path.display());
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let mut fmt = match configure_video_stream(&reader) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("ref-canvas: Media Foundation video stream config failed: {err}");
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let duration = read_duration_seconds(&reader);
    let mut audio = AudioSink::try_new(&reader);
    let video_stream_idx = resolve_stream_index(&reader, MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32);
    let has_audio = audio.is_some();
    eprintln!(
        "ref-canvas: Media Foundation opened video {}x{} (max {}x{}, duration={:.2}s, audio={})",
        fmt.width, fmt.height, max_w, max_h, duration, has_audio
    );
    {
        let mut st = shared.0.lock().unwrap();
        st.duration = duration;
    }
    let _ = ready_tx.send(Ok(()));

    let mut anchor_media = 0.0f64;
    let mut anchor_wall = Instant::now();
    let mut clock_speed = 1.0f64;
    let mut was_playing = false;
    let mut synced_first = false;

    loop {
        let (_playing, looping, muted, volume, speed, seek) = {
            let mut st = shared.0.lock().unwrap();
            loop {
                if st.stopped {
                    return;
                }
                if st.pending_seek.is_some() || (st.playing && !st.ended) {
                    break;
                }
                if let Some(sink) = &mut audio {
                    sink.set_playing(false);
                }
                was_playing = false;
                st = shared.1.wait(st).unwrap();
            }
            (st.playing, st.looping, st.muted, st.volume, st.speed, st.pending_seek.take())
        };

        if let Some(target) = seek {
            let clamped = if duration > 0.0 { target.clamp(0.0, duration) } else { target.max(0.0) };
            if let Some(sink) = &mut audio {
                sink.clear();
            }
            if seek_reader(&reader, clamped).is_ok() {
                anchor_media = clamped;
                anchor_wall = Instant::now();
                clock_speed = speed;
                // Decode up to the requested timestamp so paused scrubbing updates the canvas immediately.
                let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
                let mut best: Option<(Pixels, f64)> = None;
                for _ in 0..90 {
                    let mut flags = 0u32;
                    let mut ts = 0i64;
                    let mut sample: Option<IMFSample> = None;
                    if unsafe {
                        reader.ReadSample(video_stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
                    }.is_err() {
                        break;
                    }
                    if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0
                        && let Ok(updated) = read_video_format(&reader)
                    {
                        fmt = updated;
                    }
                    if let Some(s) = sample {
                        let sec = (ts as f64 / 10_000_000.0).max(0.0);
                        if let Some(px) = sample_to_pixels(&s, &fmt, max_w, max_h) {
                            best = Some((px, sec));
                        }
                        if sec + 0.01 >= clamped {
                            break;
                        }
                    }
                    if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                        break;
                    }
                }
                if let Some((px, sec)) = best {
                    anchor_media = sec;
                    anchor_wall = Instant::now();
                    synced_first = true;
                    let mut st = shared.0.lock().unwrap();
                    st.latest_frame = Some(px);
                    st.time = sec;
                }
            }
            continue;
        }

        if !was_playing {
            anchor_wall = Instant::now();
            clock_speed = speed;
            was_playing = true;
        } else if (clock_speed - speed).abs() > 1e-4 {
            anchor_media += anchor_wall.elapsed().as_secs_f64() * clock_speed;
            anchor_wall = Instant::now();
            clock_speed = speed;
        }

        let read_stream = if has_audio {
            MF_SOURCE_READER_ANY_STREAM.0 as u32
        } else {
            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
        };
        let mut actual_stream = 0u32;
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        let read_res = unsafe {
            reader.ReadSample(
                read_stream,
                0,
                Some(&mut actual_stream),
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )
        };
        if read_res.is_err() {
            let mut st = shared.0.lock().unwrap();
            st.ended = true;
            continue;
        }
        if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0
            && (!has_audio || actual_stream == video_stream_idx)
            && let Ok(updated) = read_video_format(&reader)
        {
            fmt = updated;
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            if looping {
                if let Some(sink) = &mut audio {
                    sink.clear();
                }
                if seek_reader(&reader, 0.0).is_ok() {
                    anchor_media = 0.0;
                    anchor_wall = Instant::now();
                    clock_speed = speed;
                    let mut st = shared.0.lock().unwrap();
                    st.time = 0.0;
                    continue;
                }
            }
            if let Some(sink) = &mut audio {
                sink.set_playing(false);
            }
            let mut st = shared.0.lock().unwrap();
            st.ended = true;
            if duration > 0.0 {
                st.time = duration;
            }
            was_playing = false;
            continue;
        }

        let Some(sample) = sample else { continue };
        let is_video = !has_audio || actual_stream == video_stream_idx;
        if !is_video {
            if let Some(sink) = &mut audio {
                sink.push_sample(&sample, muted, volume, speed);
            }
            continue;
        }

        let frame_sec = (ts as f64 / 10_000_000.0).max(0.0);
        let pixels = sample_to_pixels(&sample, &fmt, max_w, max_h);
        if !synced_first {
            synced_first = true;
            let now_media = anchor_media + anchor_wall.elapsed().as_secs_f64() * clock_speed;
            if (frame_sec - now_media).abs() > 0.25 {
                anchor_media = frame_sec;
                anchor_wall = Instant::now();
            }
        }

        // Pace video presentation against our playback clock (waking immediately on pause/seek/drop).
        loop {
            let now_media = anchor_media + anchor_wall.elapsed().as_secs_f64() * clock_speed;
            let wait_media = frame_sec - now_media;
            if wait_media <= 0.002 {
                break;
            }
            let wait_wall = Duration::from_secs_f64((wait_media / clock_speed).min(0.05));
            let st = shared.0.lock().unwrap();
            if st.stopped || !st.playing || st.pending_seek.is_some() {
                break;
            }
            if let Some(sink) = &mut audio {
                sink.flush();
            }
            let (next_st, _) = shared.1.wait_timeout(st, wait_wall).unwrap();
            if next_st.stopped || !next_st.playing || next_st.pending_seek.is_some() {
                break;
            }
            if (next_st.speed - clock_speed).abs() > 1e-4 {
                anchor_media += anchor_wall.elapsed().as_secs_f64() * clock_speed;
                anchor_wall = Instant::now();
                clock_speed = next_st.speed;
            }
        }

        let mut st = shared.0.lock().unwrap();
        if st.stopped {
            return;
        }
        if st.pending_seek.is_some() {
            continue;
        }
        if let Some(px) = pixels {
            st.latest_frame = Some(px);
        }
        st.time = frame_sec;
        if let Some(sink) = &mut audio {
            sink.flush();
        }
    }
}

/// Resolves `MF_SOURCE_READER_FIRST_VIDEO_STREAM` to its concrete 0-based stream index
/// so `MF_SOURCE_READER_ANY_STREAM` can distinguish video samples from audio samples.
fn resolve_stream_index(reader: &IMFSourceReader, fallback: u32) -> u32 {
    for index in 0u32..8 {
        let Ok(mt) = (unsafe { reader.GetNativeMediaType(index, 0) }) else { continue };
        if unsafe { mt.GetGUID(&MF_MT_MAJOR_TYPE) }.is_ok_and(|g| g == MFMediaType_Video) {
            return index;
        }
    }
    fallback
}
