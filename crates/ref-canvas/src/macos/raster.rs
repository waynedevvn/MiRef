//! Small owned wrappers around the C drawing APIs. No decoded pixels survive upload.
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use crate::protocol::TextRun;
use crate::types::{Pixels, TextPixels, display_values, rust_text, shared_text};
// Keep the framework bindings on the same objc2 ABI versions as the host. The
// narrow C wrappers below make ownership explicit across worker threads.
use objc2_core_text as _;
use objc2_image_io as _;

type Ref = *const c_void;
#[repr(C)] #[derive(Clone, Copy)] struct Point { x: f64, y: f64 }
#[repr(C)] #[derive(Clone, Copy)] struct Size { width: f64, height: f64 }
#[repr(C)] #[derive(Clone, Copy)] struct Rect { origin: Point, size: Size }
impl Rect { fn new(x: f64,y: f64,w: f64,h: f64) -> Self { Self { origin: Point { x,y }, size: Size { width:w,height:h } } } }
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFDataCreate(allocator: Ref, bytes: *const u8, length: isize) -> Ref;
    fn CFStringCreateWithBytes(allocator: Ref, bytes: *const u8, length: isize, encoding: u32, external: bool) -> Ref;
    fn CFURLCreateFromFileSystemRepresentation(allocator: Ref, bytes: *const u8, length: isize, directory: bool) -> Ref;
    fn CFDictionaryCreate(allocator: Ref, keys: *const Ref, values: *const Ref, count: isize, key_callbacks: Ref, value_callbacks: Ref) -> Ref;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFGetTypeID(value: Ref) -> usize;
    fn CFNumberGetTypeID() -> usize;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFNumberCreate(allocator: Ref, kind: isize, value: *const c_void) -> Ref;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> bool;
    fn CFAttributedStringCreate(allocator: Ref, string: Ref, attributes: Ref) -> Ref;
    static kCFBooleanTrue: Ref;
    static kCFBooleanFalse: Ref;
}
#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithURL(url: Ref, options: Ref) -> Ref;
    fn CGImageSourceCreateThumbnailAtIndex(source: Ref, index: usize, options: Ref) -> Ref;
    fn CGImageSourceCopyPropertiesAtIndex(source: Ref, index: usize, options: Ref) -> Ref;
    fn CGImageSourceGetCount(source: Ref) -> usize;
    static kCGImageSourceCreateThumbnailFromImageAlways: Ref;
    static kCGImageSourceCreateThumbnailWithTransform: Ref;
    static kCGImageSourceThumbnailMaxPixelSize: Ref;
    static kCGImageSourceShouldCache: Ref;
    static kCGImageSourceShouldCacheImmediately: Ref;
    static kCGImagePropertyGIFDictionary: Ref;
    static kCGImagePropertyGIFUnclampedDelayTime: Ref;
    static kCGImagePropertyGIFDelayTime: Ref;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: Ref) -> usize;
    fn CGImageGetHeight(image: Ref) -> usize;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    static kCGColorSpaceDisplayP3: Ref;
    static kCGColorSpaceSRGB: Ref;
    fn CGBitmapContextCreate(data: *mut c_void, width: usize, height: usize, bits: usize, stride: usize, space: Ref, flags: u32) -> Ref;
    fn CGContextDrawImage(context: Ref, rect: Rect, image: Ref);
    fn CGContextSetRGBFillColor(context: Ref, r: f64, g: f64, b: f64, a: f64);
    fn CGContextSetTextPosition(context: Ref, x: f64, y: f64);
    fn CGContextSetShouldSmoothFonts(context: Ref, smooth: bool);
    fn CGContextSetAllowsFontSmoothing(context: Ref, smooth: bool);
    fn CGDataProviderCreateWithCFData(data: Ref) -> Ref;
    fn CGFontCreateWithDataProvider(provider: Ref) -> Ref;
}
#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateWithName(name: Ref, size: f64, matrix: Ref) -> Ref;
    fn CTFontCreateCopyWithSymbolicTraits(font: Ref, size: f64, matrix: Ref, value: u32, mask: u32) -> Ref;
    fn CTFontManagerRegisterGraphicsFont(font: Ref, error: *mut Ref) -> bool;
    fn CTLineCreateWithAttributedString(string: Ref) -> Ref;
    fn CTLineGetTypographicBounds(line: Ref, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    fn CTLineDraw(line: Ref, context: Ref);
    static kCTFontAttributeName: Ref;
    static kCTKernAttributeName: Ref;
    static kCTForegroundColorFromContextAttributeName: Ref;
}
struct Owned(Ref);
impl Owned { fn new(p: Ref) -> Result<Self,String> { if p.is_null() { Err("Native raster API returned no object".into()) } else { Ok(Self(p)) } } }
impl Drop for Owned { fn drop(&mut self) { unsafe { CFRelease(self.0) } } }
unsafe fn dictionary(keys: &[Ref], values: &[Ref]) -> Result<Owned,String> {
    Owned::new(unsafe { CFDictionaryCreate(ptr::null(), keys.as_ptr(), values.as_ptr(), keys.len() as isize,
        (&raw const kCFTypeDictionaryKeyCallBacks).cast(), (&raw const kCFTypeDictionaryValueCallBacks).cast()) })
}
unsafe fn string(value: &str) -> Result<Owned,String> {
    Owned::new(unsafe { CFStringCreateWithBytes(ptr::null(), value.as_ptr(), value.len() as isize, 0x08000100, false) })
}

fn bitmap(width: usize, height: usize) -> Result<(Pixels,Owned),String> {
    if width == 0 || height == 0 || width > 16384 || height > 16384 || width*height > 256*1024*1024 {
        return Err("Raster size exceeds canvas limits".into());
    }
    let mut pixels = Pixels { width: width as u32, height: height as u32, bytes: vec![0; width*height*4], mips: Vec::new() };
    unsafe {
        let space = Owned::new(CGColorSpaceCreateWithName(if display_values() { kCGColorSpaceSRGB } else { kCGColorSpaceDisplayP3 }))?;
        let context = Owned::new(CGBitmapContextCreate(pixels.bytes.as_mut_ptr().cast(),width,height,8,width*4,space.0,0x2002))?;
        Ok((pixels,context))
    }
}
pub unsafe fn take_image(image: Ref) -> Result<Pixels,String> {
    let image = Owned::new(image)?;
    unsafe {
        let (pixels,context) = bitmap(CGImageGetWidth(image.0),CGImageGetHeight(image.0))?;
        CGContextDrawImage(context.0,Rect::new(0.,0.,pixels.width as f64,pixels.height as f64),image.0);
        Ok(pixels)
    }
}

pub fn decode_image(path: &Path, side: u32, frame: usize) -> Result<(Pixels,usize,f64),String> {
    use std::os::unix::ffi::OsStrExt;
    unsafe {
        let path = path.as_os_str().as_bytes();
        let url = Owned::new(CFURLCreateFromFileSystemRepresentation(ptr::null(),path.as_ptr(),path.len() as isize,false))?;
        let source_options = dictionary(&[kCGImageSourceShouldCache], &[kCFBooleanFalse])?;
        let source = Owned::new(CGImageSourceCreateWithURL(url.0,source_options.0))?;
        let count = CGImageSourceGetCount(source.0);
        if count == 0 { return Err("Image has no frames".into()); }
        let side = side.clamp(1,16384) as i64;
        let number = Owned::new(CFNumberCreate(ptr::null(),4,(&side as *const i64).cast()))?;
        let options = dictionary(&[kCGImageSourceCreateThumbnailFromImageAlways,kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,kCGImageSourceShouldCacheImmediately], &[kCFBooleanTrue,kCFBooleanTrue,number.0,kCFBooleanTrue])?;
        let image = Owned::new(CGImageSourceCreateThumbnailAtIndex(source.0,frame%count,options.0))?;
        let (mut pixels,context) = bitmap(CGImageGetWidth(image.0),CGImageGetHeight(image.0))?;
        CGContextDrawImage(context.0,Rect::new(0.,0.,pixels.width as f64,pixels.height as f64),image.0);
        drop(context); drop(image);
        pixels.build_mips();
        let mut delay: f64 = 0.1;
        if let Ok(properties) = Owned::new(CGImageSourceCopyPropertiesAtIndex(source.0,frame%count,ptr::null())) {
            let gif = CFDictionaryGetValue(properties.0,kCGImagePropertyGIFDictionary);
            if !gif.is_null() {
                let mut value = CFDictionaryGetValue(gif,kCGImagePropertyGIFUnclampedDelayTime);
                if value.is_null() { value = CFDictionaryGetValue(gif,kCGImagePropertyGIFDelayTime); }
                // Metadata comes from the file, so its type is checked before it is read as a number.
                if !value.is_null() && CFGetTypeID(value) == CFNumberGetTypeID() { CFNumberGetValue(value,6,(&mut delay as *mut f64).cast()); }
            }
        }
        Ok((pixels,count,if delay.is_finite() && delay >= 0.011 { delay } else { 0.1 }))
    }
}

fn register_fonts() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        for bytes in [include_bytes!("../../../ref-text/fonts/OpenSans-Regular.ttf").as_slice(),
            include_bytes!("../../../ref-text/fonts/OpenSans-Bold.ttf").as_slice()] {
            let Ok(data) = Owned::new(CFDataCreate(ptr::null(),bytes.as_ptr(),bytes.len() as isize)) else { continue; };
            let Ok(provider) = Owned::new(CGDataProviderCreateWithCFData(data.0)) else { continue; };
            let Ok(font) = Owned::new(CGFontCreateWithDataProvider(provider.0)) else { continue; };
            CTFontManagerRegisterGraphicsFont(font.0,ptr::null_mut());
        }
    });
}

pub fn raster_text(run: &TextRun, scale: f64, clip: [f64; 4]) -> Result<TextPixels,String> {
    let scale = scale.max(1e-5);
    if rust_text() { return shared_text(run,scale,clip); }
    register_fonts();
    unsafe {
        let family = if run.family == "Open Sans" { if run.weight >= 600 { "OpenSans-Bold" } else { "OpenSans-Regular" } } else { &run.family };
        let name = string(family)?;
        let font = Owned::new(CTFontCreateWithName(name.0,run.size as f64*scale,ptr::null()))?;
        let traits = u32::from(run.italic) | if run.weight >= 600 { 2 } else { 0 };
        let styled = Owned::new(CTFontCreateCopyWithSymbolicTraits(font.0,0.,ptr::null(),traits,3)).ok();
        let spacing = run.spacing as f64*scale;
        let kern = Owned::new(CFNumberCreate(ptr::null(),6,(&spacing as *const f64).cast()))?;
        let attrs = dictionary(&[kCTFontAttributeName,kCTKernAttributeName,kCTForegroundColorFromContextAttributeName],
            &[styled.as_ref().map_or(font.0,|f| f.0),kern.0,kCFBooleanTrue])?;
        let text = string(&run.text)?;
        let attributed = Owned::new(CFAttributedStringCreate(ptr::null(),text.0,attrs.0))?;
        let line = Owned::new(CTLineCreateWithAttributedString(attributed.0))?;
        let (mut ascent,mut descent,mut leading) = (0.,0.,0.);
        let width = CTLineGetTypographicBounds(line.0,&mut ascent,&mut descent,&mut leading);
        if clip[2]*scale < -2. || clip[0]*scale > width+2. || clip[3]*scale < -ascent-2. || clip[1]*scale > descent+2. { return Err("Text is outside the view".into()); }
        let x = (clip[0]*scale).floor().max(-2.);
        let right = (clip[2]*scale).ceil().min(width+2.).max(x+1.);
        let top = (clip[1]*scale).floor().max(-ascent-2.);
        let bottom = (clip[3]*scale).ceil().min(descent+2.).max(top+1.);
        let w = (right-x).ceil().clamp(1.,4096.) as usize;
        let h = (bottom-top).ceil().clamp(1.,4096.) as usize;
        let complete = x <= -2. && x+w as f64 >= width+2. && top <= -ascent-2. && top+h as f64 >= descent+2.;
        let (pixels,context) = bitmap(w,h)?;
        CGContextSetShouldSmoothFonts(context.0,false); CGContextSetAllowsFontSmoothing(context.0,false);
        CGContextSetRGBFillColor(context.0,1.,1.,1.,1.);
        CGContextSetTextPosition(context.0,-x,h as f64+top);
        CTLineDraw(line.0,context.0);
        Ok(TextPixels { pixels, rect: [(x/scale) as f32,(top/scale) as f32,w as f32/scale as f32,h as f32/scale as f32], complete })
    }
}
