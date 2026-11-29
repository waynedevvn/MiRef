//! AVPlayer owns the decoder. Pixel buffers are copied only when AVFoundation has
//! a new frame; no CPU frame is retained after the queue upload.
use std::ffi::c_void;
use std::path::Path;
use objc2::{msg_send, rc::{Allocated,Retained}, runtime::{AnyClass,AnyObject}};
use objc2_foundation::{NSNumber,NSString,NSURL,NSSize};
use crate::types::Pixels;

#[repr(C)] #[derive(Clone,Copy)]
struct Time { value:i64, scale:i32, flags:u32, epoch:i64 }
unsafe impl objc2::encode::Encode for Time {
    const ENCODING: objc2::encode::Encoding = objc2::encode::Encoding::Struct("CMTime",&[
        objc2::encode::Encoding::LongLong,objc2::encode::Encoding::Int,objc2::encode::Encoding::UInt,objc2::encode::Encoding::LongLong]);
}
unsafe impl objc2::encode::RefEncode for Time {
    const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Pointer(&<Self as objc2::encode::Encode>::ENCODING);
}
impl Time { fn seconds(self) -> f64 { if self.scale > 0 && self.flags & 1 != 0 { self.value as f64/self.scale as f64 } else { f64::NAN } } }
#[link(name = "AVFoundation",kind = "framework")]
unsafe extern "C" {}
#[link(name = "QuartzCore",kind = "framework")]
unsafe extern "C" { fn CACurrentMediaTime() -> f64; }
#[link(name = "CoreVideo",kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferLockBaseAddress(buffer: *const c_void, flags:u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *const c_void, flags:u64) -> i32;
    fn CVPixelBufferGetWidth(buffer:*const c_void) -> usize;
    fn CVPixelBufferGetHeight(buffer:*const c_void) -> usize;
    fn CVPixelBufferGetBytesPerRow(buffer:*const c_void) -> usize;
    fn CVPixelBufferGetBaseAddress(buffer:*const c_void) -> *const u8;
}
#[link(name = "CoreFoundation",kind = "framework")]
unsafe extern "C" { fn CFRelease(value:*const c_void); }

pub struct Video {
    player: Retained<AnyObject>,
    item: Retained<AnyObject>,
    output: Retained<AnyObject>,
    playing: bool,
    looping: bool,
    speed: f32,
    rewound: std::cell::Cell<f64>,
    seek_pending: std::cell::Cell<Option<(std::time::Instant, f64)>>,
}
pub struct Progress { pub time: f64, pub duration: f64, pub playing: bool }
/// AVFoundation picks a demuxer from the file extension, and library blobs are named by hash.
/// A private symlink gives each clip the extension that its header calls for.
fn playable(path:&Path) -> Result<std::path::PathBuf,String> {
    use std::io::Read;
    let mut head = [0u8;12];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut head)).map_err(|e| e.to_string())?;
    let kind = if &head[4..8] == b"ftyp" && &head[8..12] != b"qt  " { "mp4" } else { "mov" };
    let root = std::env::temp_dir().join("miref-canvas-video");
    let dir = root.join(std::process::id().to_string());
    static CLEAN: std::sync::Once = std::sync::Once::new();
    CLEAN.call_once(|| { let _ = std::fs::remove_dir_all(&root); });
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = path.file_name().ok_or("Video has no file name")?;
    let link = dir.join(name).with_extension(kind);
    if std::fs::read_link(&link).ok().as_deref() != Some(path) {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(path,&link).map_err(|e| e.to_string())?;
    }
    Ok(link)
}
pub fn poster(path:&Path, side:u32) -> Result<Pixels,String> {
    let path = playable(path)?;
    let path = path.to_str().ok_or("Video path is not UTF-8")?;
    unsafe {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let class = AnyClass::get(c"AVURLAsset").ok_or("AVURLAsset is unavailable")?;
        let asset:Option<Retained<AnyObject>> = msg_send![class,URLAssetWithURL:&*url,options:std::ptr::null::<AnyObject>()];
        let asset = asset.ok_or("Video could not be opened")?;
        let class = AnyClass::get(c"AVAssetImageGenerator").ok_or("Video poster generator is unavailable")?;
        let generator:Option<Retained<AnyObject>> = msg_send![class,assetImageGeneratorWithAsset:&*asset];
        let generator = generator.ok_or("Video has no picture track")?;
        let _:() = msg_send![&*generator,setAppliesPreferredTrackTransform:true];
        let _:() = msg_send![&*generator,setMaximumSize:NSSize::new(side as f64,side as f64)];
        let time = Time { value:0,scale:1,flags:1,epoch:0 };
        let image:*const c_void = msg_send![&*generator,copyCGImageAtTime:time,actualTime:std::ptr::null_mut::<Time>(),error:std::ptr::null_mut::<*mut AnyObject>()];
        super::raster::take_image(image)
    }
}
impl Video {
    pub fn new(path:&Path, width:f64, height:f64) -> Result<Self,String> {
        let path = playable(path)?;
        let path = path.to_str().ok_or("Video path is not UTF-8")?;
        unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            let class = AnyClass::get(c"AVPlayer").ok_or("AVPlayer is unavailable")?;
            let player:Option<Retained<AnyObject>> = msg_send![class, playerWithURL:&*url];
            let player = player.ok_or("Video could not be opened")?;
            let _:() = msg_send![&*player,setMuted:true];
            let _:() = msg_send![&*player,setActionAtItemEnd:2isize];
            let item:Option<Retained<AnyObject>> = msg_send![&*player,currentItem];
            let item = item.ok_or("Video has no playable item")?;
            let _:() = msg_send![&*item,setPreferredMaximumResolution:NSSize::new(width,height)];
            let number = NSNumber::new_u32(0x42475241); // kCVPixelFormatType_32BGRA
            let dictionary = AnyClass::get(c"NSDictionary").ok_or("NSDictionary is unavailable")?;
            let attrs:Retained<AnyObject> = msg_send![dictionary,dictionaryWithObject:&*number,forKey:&*NSString::from_str("PixelFormatType")];
            let output_class = AnyClass::get(c"AVPlayerItemVideoOutput").ok_or("Video output is unavailable")?;
            let allocated:Allocated<AnyObject> = msg_send![output_class,alloc];
            let output:Option<Retained<AnyObject>> = msg_send![allocated,initWithPixelBufferAttributes:&*attrs];
            let output = output.ok_or("Video output could not be created")?;
            let _:() = msg_send![&*output,setSuppressesPlayerRendering:true];
            let _:() = msg_send![&*item,addOutput:&*output];
            Ok(Self {
                player,
                item,
                output,
                playing: false,
                looping: true,
                speed: 1.0,
                rewound: std::cell::Cell::new(f64::NEG_INFINITY),
                seek_pending: std::cell::Cell::new(None),
            })
        }
    }
    pub fn set_playing(&mut self, playing: bool) {
        if self.playing == playing { return; }
        self.playing = playing;
        unsafe {
            if playing {
                let _: () = msg_send![&*self.player, setRate: self.speed];
            } else {
                let _: () = msg_send![&*self.player, pause];
            }
        }
    }
    pub fn set_looping(&mut self, looping: bool) {
        if self.looping == looping { return; }
        self.looping = looping;
        // AVPlayerActionAtItemEndPause = 1, AVPlayerActionAtItemEndNone = 2.
        let action: isize = if looping { 2 } else { 1 };
        unsafe { let _: () = msg_send![&*self.player, setActionAtItemEnd: action]; }
    }
    pub fn set_audio(&mut self, muted: bool, volume: f64, speed: f64) {
        let rate = speed.clamp(0.25, 4.) as f32;
        let rate_changed = (self.speed - rate).abs() > 1e-4;
        self.speed = rate;
        unsafe {
            let _: () = msg_send![&*self.player, setMuted: muted];
            let _: () = msg_send![&*self.player, setVolume: volume.clamp(0., 1.) as f32];
            if self.playing && rate_changed {
                let _: () = msg_send![&*self.player, setRate: rate];
            }
        }
    }
    pub fn seek(&mut self, seconds: f64) {
        let target = seconds.max(0.);
        let time = Time { value: (target * 600.).round() as i64, scale: 600, flags: 1, epoch: 0 };
        let zero = Time { value: 0, scale: 600, flags: 1, epoch: 0 };
        self.seek_pending.set(Some((std::time::Instant::now(), target)));
        unsafe { let _: () = msg_send![&*self.player, seekToTime: time, toleranceBefore: zero, toleranceAfter: zero]; }
    }
    pub fn frame(&self) -> Option<Pixels> {
        unsafe {
            let time = if self.playing {
                let current: Time = msg_send![&*self.player, currentTime];
                let duration: Time = msg_send![&*self.item, duration];
                // A seek takes a moment to land; asking again every tick would restart it.
                if self.looping
                    && duration.seconds().is_finite()
                    && duration.seconds() > 0.0
                    && current.seconds() >= duration.seconds() - 0.02
                    && CACurrentMediaTime() - self.rewound.get() > 0.5
                {
                    self.rewound.set(CACurrentMediaTime());
                    let zero = Time { value: 0, scale: 600, flags: 1, epoch: 0 };
                    let _: () = msg_send![&*self.player, seekToTime: zero, toleranceBefore: zero, toleranceAfter: zero];
                    let _: () = msg_send![&*self.player, setRate: self.speed];
                }
                let t: Time = msg_send![&*self.output, itemTimeForHostTime: CACurrentMediaTime()];
                t
            } else if let Some((since, _)) = self.seek_pending.get() {
                if since.elapsed() > std::time::Duration::from_millis(600) {
                    self.seek_pending.set(None);
                    return None;
                }
                let t: Time = msg_send![&*self.player, currentTime];
                t
            } else {
                return None;
            };
            let fresh: bool = msg_send![&*self.output, hasNewPixelBufferForItemTime: time];
            if !fresh { return None; }
            let buffer: *const c_void = msg_send![&*self.output, copyPixelBufferForItemTime: time, itemTimeForDisplay: std::ptr::null_mut::<Time>()];
            if buffer.is_null() { return None; }
            if !self.playing {
                self.seek_pending.set(None);
            }
            if CVPixelBufferLockBaseAddress(buffer, 1) != 0 { CFRelease(buffer); return None; }
            let width = CVPixelBufferGetWidth(buffer); let height = CVPixelBufferGetHeight(buffer);
            let stride = CVPixelBufferGetBytesPerRow(buffer); let base = CVPixelBufferGetBaseAddress(buffer);
            let pixels = if !base.is_null() && width > 0 && height > 0 && width <= 8192 && height <= 8192 && width * height <= 12_400_000 && stride >= width * 4 {
                let mut bytes = vec![0; width * height * 4];
                for y in 0..height { std::ptr::copy_nonoverlapping(base.add(y * stride), bytes.as_mut_ptr().add(y * width * 4), width * 4); }
                Some(Pixels { width: width as u32, height: height as u32, bytes, mips: Vec::new() })
            } else { None };
            CVPixelBufferUnlockBaseAddress(buffer, 1); CFRelease(buffer);
            pixels
        }
    }
    pub fn progress(&self) -> Progress {
        unsafe {
            let current: Time = msg_send![&*self.player, currentTime];
            let duration: Time = msg_send![&*self.item, duration];
            let dur = duration.seconds().max(0.);
            let mut time = current.seconds().max(0.);
            let mut in_flight_seek = false;
            if let Some((since, target)) = self.seek_pending.get() {
                let landed = (time - target).abs() < 0.25;
                let expired = since.elapsed() > std::time::Duration::from_millis(600);
                if landed || expired {
                    if self.playing || expired {
                        self.seek_pending.set(None);
                    }
                } else {
                    time = if dur.is_finite() && dur > 0.0 { target.min(dur) } else { target };
                    in_flight_seek = true;
                }
            }
            let mut playing = self.playing;
            if playing && !in_flight_seek && !self.looping && dur.is_finite() && dur > 0.0 && time >= dur - 0.05 {
                let rate: f32 = msg_send![&*self.player, rate];
                if rate == 0.0 {
                    playing = false;
                }
            }
            Progress { time, duration: dur, playing }
        }
    }
}
impl Drop for Video { fn drop(&mut self) { self.set_playing(false); } }
