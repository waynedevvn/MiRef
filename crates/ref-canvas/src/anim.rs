//! Frames of animated GIF and WebP files, read in order.
//!
//! Every frame of such a file builds on the ones before it. One reader per playing file therefore walks through it once
//! per loop on its own thread; asking for the next frame costs one frame, not a new pass over the file.
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use image::{AnimationDecoder, DynamicImage, Frames, ImageDecoder, Limits, RgbaImage, imageops::FilterType};

use crate::types::Pixels;

const MAX_DIM: u32 = 16384;
const MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
/// Frames wanted ahead of the shown one; also how many the reader keeps when they are asked for out of order.
pub(crate) const AHEAD: usize = 3;
/// A reader nobody asked for this long (a paused, cached or closed animation) ends and frees its canvas.
const IDLE: Duration = Duration::from_secs(4);

pub(crate) fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    limits
}

/// Straight RGBA8 to premultiplied BGRA8, with the 2-level mip chain.
pub(crate) fn rgba_to_premul_bgra(rgba: &RgbaImage, build_mips: bool) -> Result<Pixels, String> {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM || (w as u64) * (h as u64) > MAX_ALLOC_BYTES {
        return Err("Raster size exceeds canvas limits".into());
    }
    let raw = rgba.as_raw();
    let mut bytes = vec![0u8; raw.len()];
    for (src, dst) in raw.chunks_exact(4).zip(bytes.chunks_exact_mut(4)) {
        let [r, g, b, a] = [src[0], src[1], src[2], src[3]];
        if a == 255 {
            dst.copy_from_slice(&[b, g, r, 255]);
        } else if a != 0 {
            let mul = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
            dst.copy_from_slice(&[mul(b), mul(g), mul(r), a]);
        }
    }
    let mut pixels = Pixels { width: w, height: h, bytes, mips: Vec::new() };
    if build_mips {
        pixels.build_mips();
    }
    Ok(pixels)
}

pub(crate) fn downscale_rgba(rgba: RgbaImage, side: u32) -> RgbaImage {
    let side = side.clamp(1, MAX_DIM);
    if rgba.width() <= side && rgba.height() <= side {
        return rgba;
    }
    DynamicImage::ImageRgba8(rgba).resize(side, side, FilterType::Triangle).into_rgba8()
}

/// Browsers play a delay of 0 or 1 hundredths as 100 ms; so do files made for them.
pub(crate) fn frame_delay_seconds(delay: image::Delay) -> f64 {
    let (num, den) = delay.numer_denom_ms();
    let sec = if den == 0 { 0.1 } else { num as f64 / (den as f64 * 1000.0) };
    if sec.is_finite() && sec >= 0.011 { sec } else { 0.1 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind { Gif, Webp }

/// Kind, frame count and (see [`steady`]) the one delay of all frames, from the file's block structure alone.
/// `None`: not an animation.
fn probe(path: &Path) -> Option<(Kind, usize, Option<f64>)> {
    let mut file = BufReader::new(File::open(path).ok()?);
    let mut head = [0u8; 12];
    file.read_exact(&mut head).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let (kind, delays) = if head.starts_with(b"GIF8") {
        (Kind::Gif, gif_delays(&mut file))
    } else if head.starts_with(b"RIFF") && &head[8..] == b"WEBP" {
        (Kind::Webp, webp_delays(&mut file))
    } else {
        return None;
    };
    (delays.len() > 1).then(|| (kind, delays.len(), steady(&delays)))
}

/// GIF counts in hundredths of a second, so a 30 fps file says 30, 30, 40 ms (60 fps: 10, 20, 20). Those are one rate,
/// rounded: every frame gets the average, seconds, and the loop keeps its length. `None` when the file means its delays.
fn steady(delays_ms: &[u32]) -> Option<f64> {
    let (min, max) = (*delays_ms.iter().min()?, *delays_ms.iter().max()?);
    if max == min || max - min > 10 || max <= 10 { return None; }
    Some(delays_ms.iter().map(|&ms| f64::from(ms)).sum::<f64>() / delays_ms.len() as f64 / 1000.0)
}

/// The delay in milliseconds of each image block of a GIF. A cut file gives what is there; the reader corrects a last
/// frame that does not decode.
fn gif_delays(file: &mut (impl Read + Seek)) -> Vec<u32> {
    fn table(flags: u8) -> i64 { if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 } }
    fn byte(file: &mut impl Read) -> Option<u8> {
        let mut b = [0];
        file.read_exact(&mut b).ok().map(|_| b[0])
    }
    fn blocks(file: &mut (impl Read + Seek)) -> Option<()> {
        loop {
            match byte(file)? {
                0 => return Some(()),
                n => { file.seek(SeekFrom::Current(i64::from(n))).ok()?; }
            }
        }
    }
    let mut delays = Vec::new();
    let mut delay = 0;
    let mut walk = || -> Option<()> {
        let mut head = [0u8; 13];
        file.read_exact(&mut head).ok()?;
        file.seek(SeekFrom::Current(table(head[10]))).ok()?;
        loop {
            match byte(file)? {
                0x21 if byte(file)? == 0xf9 => {
                    let mut control = [0u8; 5];
                    file.read_exact(&mut control).ok()?;
                    delay = u32::from(u16::from_le_bytes([control[2], control[3]])) * 10;
                    // Its last byte and the end of the block.
                    file.seek(SeekFrom::Current(i64::from(control[0]) - 4)).ok()?;
                    blocks(file)?;
                }
                0x21 => blocks(file)?,
                0x2c => {
                    let mut descriptor = [0u8; 9];
                    file.read_exact(&mut descriptor).ok()?;
                    file.seek(SeekFrom::Current(table(descriptor[8]) + 1)).ok()?;
                    delays.push(std::mem::take(&mut delay));
                    blocks(file)?;
                }
                _ => return None,
            }
        }
    };
    let _ = walk();
    delays
}

/// The duration in milliseconds of each `ANMF` chunk of a WebP.
fn webp_delays(file: &mut (impl Read + Seek)) -> Vec<u32> {
    let mut delays = Vec::new();
    let mut walk = || -> Option<()> {
        file.seek(SeekFrom::Start(12)).ok()?;
        loop {
            let mut head = [0u8; 8];
            file.read_exact(&mut head).ok()?;
            let size = i64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
            let mut read = 0;
            if &head[..4] == b"ANMF" && size >= 16 {
                let mut frame = [0u8; 16];
                file.read_exact(&mut frame).ok()?;
                read = 16;
                delays.push(u32::from_le_bytes([frame[12], frame[13], frame[14], 0]));
            }
            file.seek(SeekFrom::Current(size + (size & 1) - read)).ok()?;
        }
    };
    let _ = walk();
    delays
}

fn open(path: &Path, kind: Kind) -> Result<Frames<'static>, String> {
    let file = BufReader::new(File::open(path).map_err(|e| format!("Open image failed: {e}"))?);
    Ok(match kind {
        Kind::Gif => {
            let mut decoder = image::codecs::gif::GifDecoder::new(file).map_err(|e| format!("GIF decode failed: {e}"))?;
            decoder.set_limits(decode_limits()).map_err(|e| format!("GIF limits failed: {e}"))?;
            decoder.into_frames()
        }
        Kind::Webp => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(file).map_err(|e| format!("WebP decode failed: {e}"))?;
            decoder.set_limits(decode_limits()).map_err(|e| format!("WebP limits failed: {e}"))?;
            decoder.into_frames()
        }
    })
}

struct Frame { image: RgbaImage, delay: f64, count: usize }

struct Reader {
    path: PathBuf,
    kind: Kind,
    count: usize,
    /// One delay for all frames, instead of the ones written in the file.
    delay: Option<f64>,
    frames: Option<Frames<'static>>,
    /// Index of the frame `frames` gives next.
    next: usize,
    /// Frames walked over on the way to a later one: workers ask for the next few at the same time.
    passed: VecDeque<(usize, RgbaImage, f64)>,
    /// Frames decoded so far, for tests.
    decoded: usize,
}

impl Reader {
    fn new(path: PathBuf, kind: Kind, count: usize, delay: Option<f64>) -> Self {
        Self { path, kind, count, delay, frames: None, next: 0, passed: VecDeque::new(), decoded: 0 }
    }

    /// How many frames away `frame` is, going forward.
    fn distance(&self, frame: usize) -> usize {
        let frame = frame % self.count;
        if self.passed.iter().any(|(index, ..)| *index == frame) { return 0; }
        (frame + self.count - self.next.min(self.count - 1)) % self.count
    }

    fn frame(&mut self, frame: usize) -> Result<Frame, String> {
        let mut target = frame % self.count;
        loop {
            if let Some(at) = self.passed.iter().position(|(index, ..)| *index == target) {
                let (_, image, delay) = self.passed.remove(at).expect("position just found");
                return Ok(Frame { image, delay, count: self.count });
            }
            if self.frames.is_none() || self.next > target {
                self.frames = Some(open(&self.path, self.kind)?);
                self.next = 0;
            }
            match self.frames.as_mut().and_then(Iterator::next) {
                Some(Ok(item)) => {
                    let (index, delay) = (self.next, self.delay.unwrap_or_else(|| frame_delay_seconds(item.delay())));
                    self.next += 1;
                    self.decoded += 1;
                    if index == target { return Ok(Frame { image: item.into_buffer(), delay, count: self.count }); }
                    if self.passed.len() >= AHEAD { self.passed.pop_front(); }
                    self.passed.push_back((index, item.into_buffer(), delay));
                }
                // The file ends early or breaks here: the animation is what came before.
                end => {
                    if self.next == 0 {
                        return Err(match end {
                            Some(Err(e)) => format!("Failed to decode animation frame: {e}"),
                            _ => "Image has no frames".into(),
                        });
                    }
                    self.count = self.next;
                    self.frames = None;
                    self.passed.retain(|(index, ..)| *index < self.count);
                    target = frame % self.count;
                }
            }
        }
    }
}

struct Ask { frame: usize, reply: Sender<Result<Frame, String>> }

fn serve(mut reader: Reader, asks: &Receiver<Ask>) {
    let mut waiting: Vec<Ask> = Vec::new();
    loop {
        if waiting.is_empty() {
            match asks.recv_timeout(IDLE) {
                Ok(ask) => waiting.push(ask),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
            }
        }
        waiting.extend(asks.try_iter());
        // Nearest first: a wrapped "frame 0" before "last frame" would restart the file twice.
        let at = (0..waiting.len()).min_by_key(|&i| reader.distance(waiting[i].frame)).expect("one waits");
        let ask = waiting.swap_remove(at);
        let _ = ask.reply.send(reader.frame(ask.frame));
    }
}

/// A reader's thread; `alive` ends with it.
#[derive(Clone)]
struct Handle { asks: Sender<Ask>, alive: Weak<()> }

static READERS: LazyLock<Mutex<HashMap<(u64, PathBuf), Handle>>> = LazyLock::new(Default::default);

/// One frame of an animated file for the canvas `renderer`: pixels at most `side` wide, frame count and delay in
/// seconds. `None` when the file is no animation.
pub(crate) fn decode(renderer: u64, path: &Path, side: u32, frame: usize) -> Option<Result<(Pixels, usize, f64), String>> {
    let key = (renderer, path.to_owned());
    // An idle reader may end just as it is asked: start it again.
    for _ in 0..3 {
        let known = READERS.lock().unwrap().get(&key).filter(|h| h.alive.strong_count() > 0).cloned();
        let handle = match known {
            Some(handle) => handle,
            None => {
                let (kind, count, delay) = probe(path)?;
                let mut readers = READERS.lock().unwrap();
                // Another worker may have started it meanwhile.
                match readers.get(&key).filter(|h| h.alive.strong_count() > 0).cloned() {
                    Some(handle) => handle,
                    None => {
                        let (asks, waiting) = channel();
                        let running = Arc::new(());
                        let handle = Handle { asks, alive: Arc::downgrade(&running) };
                        let path = path.to_owned();
                        let started = std::thread::Builder::new().name("ref-canvas-anim".into()).spawn(move || {
                            let _running = running;
                            // The decoder cannot change threads, so it starts and ends in this one.
                            serve(Reader::new(path, kind, count, delay), &waiting);
                        });
                        if let Err(e) = started { return Some(Err(format!("Start animation reader failed: {e}"))); }
                        readers.retain(|_, h| h.alive.strong_count() > 0);
                        readers.insert(key.clone(), handle.clone());
                        handle
                    }
                }
            }
        };
        let (reply, answer) = channel();
        if handle.asks.send(Ask { frame, reply }).is_ok() && let Ok(answer) = answer.recv() {
            return Some(answer.and_then(|f| {
                Ok((rgba_to_premul_bgra(&downscale_rgba(f.image, side), true)?, f.count, f.delay))
            }));
        }
    }
    Some(Err("Animation reader stopped".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, codecs::gif::GifEncoder};

    fn gif(frames: u8, delay_ms: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        for i in 0..frames {
            let image = RgbaImage::from_pixel(8, 4, image::Rgba([i * 20, 0, 0, 255]));
            encoder.encode_frame(image::Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1))).unwrap();
        }
        drop(encoder);
        bytes
    }

    fn file(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("miref-anim-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn red(result: &(Pixels, usize, f64)) -> u8 { result.0.bytes[2] }

    #[test]
    fn a_loop_decodes_each_frame_once() {
        let path = file("loop.gif", &gif(10, 30));
        let (kind, count, delay) = probe(&path).unwrap();
        assert_eq!((kind, count, delay), (Kind::Gif, 10, None));
        let mut reader = Reader::new(path.clone(), kind, count, delay);
        for i in 0..30 {
            let frame = reader.frame(i % 10).unwrap();
            assert_eq!((frame.count, frame.delay), (10, 0.03));
        }
        assert_eq!(reader.decoded, 30, "one decode per shown frame, on every loop");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_rate_rounded_to_hundredths_plays_evenly() {
        // As exported at 30 and 60 fps.
        assert!((steady(&[30, 30, 40]).unwrap() - 1.0 / 30.0).abs() < 1e-9);
        assert!((steady(&[10, 20, 20]).unwrap() - 1.0 / 60.0).abs() < 1e-9);
        for meant in [&[30, 30, 30][..], &[30, 30, 500], &[0, 10, 10], &[100, 150]] { assert_eq!(steady(meant), None, "{meant:?}"); }
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        for (i, ms) in [30, 30, 40, 30, 30, 40].into_iter().enumerate() {
            let image = RgbaImage::from_pixel(8, 4, image::Rgba([i as u8 * 20, 0, 0, 255]));
            encoder.encode_frame(image::Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(ms, 1))).unwrap();
        }
        drop(encoder);
        let path = file("thirty.gif", &bytes);
        for i in 0..6 {
            let (_, count, delay) = decode(902, &path, 64, i).unwrap().unwrap();
            assert_eq!(count, 6);
            assert!((delay - 1.0 / 30.0).abs() < 1e-9);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn frames_asked_ahead_and_out_of_order_need_no_second_pass() {
        let path = file("order.gif", &gif(10, 30));
        let mut reader = Reader::new(path.clone(), Kind::Gif, 10, None);
        for i in [0, 3, 1, 2, 5, 4, 6] {
            let image = reader.frame(i).unwrap().image;
            assert!(image.get_pixel(0, 0)[0].abs_diff(i as u8 * 20) < 6, "frame {i}");
        }
        assert_eq!(reader.decoded, 7);
        assert!(reader.distance(9) < reader.distance(0), "the end before the next loop");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_cut_file_loops_over_the_frames_it_has() {
        let whole = gif(6, 30);
        let path = file("cut.gif", &whole[..whole.len() * 2 / 3]);
        let counted = probe(&path).unwrap().1;
        let mut reader = Reader::new(path.clone(), Kind::Gif, counted, None);
        for i in 0..counted { reader.frame(i).unwrap(); }
        assert!(reader.count >= 2 && reader.count <= counted);
        assert!(reader.frame(reader.count).is_ok(), "goes on from the start");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn decode_answers_any_frame_and_leaves_stills_alone() {
        let path = file("any.gif", &gif(5, 0));
        for i in [0, 4, 2, 0, 1] {
            let got = decode(900, &path, 64, i).unwrap().unwrap();
            assert!(red(&got).abs_diff(i as u8 * 20) < 6, "frame {i}");
            assert_eq!((got.1, got.2), (5, 0.1), "no delay plays as 100 ms");
        }
        let still = file("still.gif", &gif(1, 30));
        assert!(decode(900, &still, 64, 0).is_none());
        for path in [path, still] { std::fs::remove_file(path).unwrap(); }
    }

    /// `cargo test -p ref-canvas --release anim_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "measures"]
    fn anim_speed() {
        for (w, h, frames) in [(500u32, 500u32, 100u32), (1920, 1080, 40)] {
            let mut bytes = Vec::new();
            let mut encoder = GifEncoder::new_with_speed(&mut bytes, 30);
            for i in 0..frames {
                let image = RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x + i * 7) as u8, (y + i * 3) as u8, ((x ^ y) + i) as u8, 255]));
                encoder.encode_frame(image::Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(20, 1))).unwrap();
            }
            drop(encoder);
            let path = file(&format!("speed-{w}.gif"), &bytes);
            let start = std::time::Instant::now();
            for i in 0..frames as usize { decode(901, &path, w, i).unwrap().unwrap(); }
            let new = start.elapsed().as_secs_f64() * 1000. / f64::from(frames);
            #[cfg(target_os = "macos")]
            use crate::macos::raster::decode_image;
            #[cfg(target_os = "windows")]
            use crate::windows::raster::decode_image;
            #[cfg(target_os = "linux")]
            use crate::linux::raster::decode_image;
            let picks: Vec<usize> = (0..frames as usize).step_by(8).collect();
            let start = std::time::Instant::now();
            for &i in &picks { decode_image(&path, w, i).unwrap(); }
            let old = start.elapsed().as_secs_f64() * 1000. / picks.len() as f64;
            println!("{w}x{h}, {frames} frames: {new:.1} ms a frame in order, {old:.1} ms from the start of the file");
            std::fs::remove_file(path).unwrap();
        }
    }
}
