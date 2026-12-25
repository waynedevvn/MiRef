use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use bytemuck::{Pod, Zeroable};
use ref_text::atlas::{PageKind, Upload};

/// Short side over long side of a picture's native size, in (0, 1]. The scene sends
/// `[16384, 16384]` when the size is unknown, which gives 1 (a square: the safe guess).
fn short_side_ratio(native: [u32; 2]) -> f64 {
    let long = native[0].max(native[1]).max(1) as f64;
    (native[0].min(native[1]) as f64 / long).clamp(1e-4, 1.)
}

/// `source@side#frame` filed under the side actually decoded, `source@got#frame`.
fn canonical_key(key: &str, got: u32) -> String {
    // Split from the right, like `note_decoded_frame`: a source may itself contain `#` or `@`.
    let (head, frame) = key.rsplit_once('#').map_or((key, None), |(h, f)| (h, Some(f)));
    let Some((source, _)) = head.rsplit_once('@') else { return key.to_owned() };
    match frame { Some(f) => format!("{source}@{got}#{f}"), None => format!("{source}@{got}") }
}

/// The source a texture key belongs to: `source@side#frame` minus its rightmost side and frame, or
/// `source` unchanged when it carries neither. A source containing `@` or `#` still matches exactly.
fn key_source(key: &str) -> &str {
    if let Some(source) = key.strip_prefix("preview:") { return source; }
    let head = key.rsplit_once('#').map_or(key, |(head, _frame)| head);
    head.rsplit_once('@').map_or(head, |(source, _side)| source)
}

/// The picture a source shows. A stand-in is named `<small file>~<original>` or `look:<blur>~<original>`.
fn picture_of(source: &str) -> &str { source.rsplit_once('~').map_or(source, |(_, original)| original) }
fn look_of(source: &str) -> Option<&str> { source.strip_prefix("look:")?.split('~').next() }
/// Longest side of a decoded blur.
const LOOK_SIDE: u32 = 32;
const LOOKS_PER_FRAME: usize = 48;

#[derive(Default)]
struct ImageLod {
    zoom_side: u32,
    side: u32,
}

impl ImageLod {
    fn update(&mut self, needed: f64, native: u32, fair: f64) -> u32 {
        let needed = needed.max(1.);
        let fair = fair.max(1.);
        let previous = f64::from(self.zoom_side);
        let zoom_side = if needed >= previous * 0.45 && needed <= previous * 1.10 {
            self.zoom_side
        } else {
            2f64.powf(needed.log2().ceil()).clamp(1., 4096.) as u32
        };
        let wanted = zoom_side.min(native);
        let retained = self.side.min(wanted);
        let fair_side = fair.min(4096.) as u32;
        let affordable = if fair_side >= wanted { wanted } else { 1 << fair_side.ilog2() };
        // Memory scales with the square of the side. Keep the current mip until its fair
        // share falls below half its byte cost. An upgrade must fit the full share.
        let tolerated_side = (fair * std::f64::consts::SQRT_2) as u32;
        self.side = if tolerated_side < retained {
            1 << tolerated_side.ilog2()
        } else {
            retained.max(affordable)
        };
        self.zoom_side = zoom_side;
        self.side
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ViewportProximity { Offscreen, Near, Visible }

fn viewport_proximity(bounds: WorldBounds, viewport: WorldBounds, margin: WorldBounds) -> ViewportProximity {
    if bounds.intersects(viewport) { ViewportProximity::Visible }
    else if bounds.intersects(margin) { ViewportProximity::Near }
    else { ViewportProximity::Offscreen }
}

fn viewport_margin(viewport: WorldBounds) -> WorldBounds {
    let [w, h] = [viewport.max[0] - viewport.min[0], viewport.max[1] - viewport.min[1]];
    WorldBounds::rect(viewport.min[0] - w / 2., viewport.min[1] - h / 2., w * 2., h * 2.)
}

/// File one decoded frame against the animation that asked for it: its frame count and delay belong
/// to that source only. Stills also decode as `#0`, so matching by frame index alone would reset
/// another GIF's count to one and stall its playback.
fn note_decoded_frame(gifs: &mut HashMap<u32, Gif>, key: &str, delay: f64, count: usize, now: Instant) {
    let Some((head, frame)) = key.rsplit_once('#') else { return };
    // `source@side#frame`; the rightmost `@` splits the side, so a source may itself contain one.
    let source = head.rsplit_once('@').map_or(head, |(source, _side)| source);
    let frame = frame.parse::<usize>().ok();
    for gif in gifs.values_mut().filter(|gif| gif.source == source) {
        let was_still = gif.count <= 1;
        gif.count = count.max(1);
        if gif.count > 1 && gif.index >= gif.count {
            gif.index %= gif.count;
        }
        if frame == Some(gif.index) {
            gif.delay = delay;
            if was_still { gif.due = now + Duration::from_secs_f64(delay); }
        }
    }
}

#[cfg(test)]
use ref_text::field::PAGE;
use crate::{
    assets,
    glyphs::{GlyphSpan, Glyphs},
    mailbox::Mailbox,
    media::{self, Pool, Request},
    protocol::*,
    scene::{Bounds as WorldBounds, Scene},
    types::{
        Board, Bounds, Media, MediaProgress, PerfMode, Pixels, RenderedImage, Stats, TextMode,
        TextPixels, colour_raster, display_values, encode_pixels_png, encode_rgba_png,
        env_text_mode, p3_to_srgb_rgb, perf_epoch, performance_mode, resolve_set_text_mode,
        rgba_to_bgra, rust_text, screen_color_profile, text_mode_for,
    },
    MAX_TEXTURE_BUDGET, MIN_TEXTURE_BUDGET, TEXTURE_BUDGET,
};

#[cfg(target_os = "macos")]
use objc2::{rc::Retained, runtime::ProtocolObject};
#[cfg(target_os = "macos")]
use objc2_metal::{
    MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode,
    MTLTexture, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
};
#[cfg(target_os = "macos")]
use objc2_quartz_core::CAMetalLayer;

#[cfg(target_os = "macos")]
use crate::macos::{raster, video::{self, Video}};
#[cfg(target_os = "windows")]
use crate::windows::{raster, video::{self, Video}};
#[cfg(target_os = "linux")]
use crate::linux::{raster, video::{self, Video}};

#[cfg(target_os = "macos")]
pub(crate) type PlatformSurface<'a> = &'a CAMetalLayer;
#[cfg(target_os = "windows")]
pub(crate) type PlatformSurface<'a> = crate::windows::Surface;
#[cfg(target_os = "linux")]
pub(crate) type PlatformSurface<'a> = crate::linux::Surface;

#[repr(C, align(16))] #[derive(Clone, Copy, Pod, Zeroable)]
struct Shape {
    row0: [f32;4], row1: [f32;4], rect: [f32;4], fill: [f32;4], stroke: [f32;4],
    params: [f32;4], uv: [f32;4], grid: [f32;4], timing: [f32;4],
    adjust0: [f32;4], adjust1: [f32;4], adjust2: [f32;4],
}
#[repr(C)] #[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex { point: [f32;2], index: u32, edge: f32, normal: [f32;2] }
#[repr(C)] #[derive(Clone, Copy, Pod, Zeroable)]
struct Camera { row0: [f32;4], row1: [f32;4], viewport: [f32;4], state: [f32;4], origin: [f32;4] }

#[cfg(target_os = "macos")]
type RawTexture = Retained<ProtocolObject<dyn MTLTexture>>;
#[cfg(not(target_os = "macos"))]
type RawTexture = ();

struct Picture {
    /// Set when the CPU can write this texture directly (macOS unified memory).
    #[cfg(target_os = "macos")]
    raw: Option<RawTexture>,
    _texture: wgpu::Texture, linear: wgpu::BindGroup, nearest: wgpu::BindGroup,
    bytes: u64, side: u32, born: f32, touched: Instant, delay: f64, frame_count: usize,
}

struct ParkedBoard {
    textures: HashMap<String, Picture>,
    native_sides: HashMap<String, u32>,
    bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Detach {
    Park,
    Release,
}

struct Call { range: std::ops::Range<u32>, texture: String, nearest: bool }
struct GpuBatch {
    bind: wgpu::BindGroup,
    _shapes: wgpu::Buffer, vertices: wgpu::Buffer, calls: Vec<Call>,
    multisampled: bool,
}
// GPU shape tags shared with canvas.wgsl. Tags 5 and 6 are lasso images and colour glyphs.
/// Image flag: the picture is still on its way (`ref_core::sync::picture_arriving`).
const ARRIVING: u8 = 0x40;
/// A slow wash of light needs no more frames than this.
const ARRIVING_FRAME: Duration = Duration::from_millis(33);
const SDF_GLYPH_TAG: f32 = 7.;
const PATH_MSAA_SAMPLES: u32 = 4;

type PathVertex = ([f32; 2], f32, [f32; 2]);

struct Batch {
    root: u32,
    leaf_revision: Option<u64>,
    gpu: Option<GpuBatch>,
}
#[derive(Default)]
struct Build { root: u32, origin: [f64;2], shapes: Vec<Shape>, vertices: Vec<Vertex>, calls: Vec<Call>, multisampled: bool }
impl Build {
    fn add(&mut self, shape: Shape, texture: String, nearest: bool, points: Option<&[PathVertex]>) {
        let index = self.shapes.len() as u32;
        self.shapes.push(shape);
        let start = self.vertices.len() as u32;
        if let Some(points) = points {
            self.vertices.extend(points.iter().map(|&(point,edge,normal)| Vertex { point,index,edge,normal }));
        } else {
            self.vertices.extend([[-1.,-1.],[1.,-1.],[-1.,1.],[-1.,1.],[1.,-1.],[1.,1.]].map(|point| Vertex { point,index,edge:1.,normal:[0.;2] }));
        }
        let end = self.vertices.len() as u32;
        if let Some(last) = self.calls.last_mut() {
            if last.texture == texture && last.nearest == nearest { last.range.end = end; return; }
        }
        self.calls.push(Call { range: start..end,texture,nearest });
    }
    fn add_glyphs(&mut self, shape: Shape, spans: &[GlyphSpan]) {
        let mut field = None;
        let mut bitmap = None;
        for span in spans {
            let index = *match span.kind {
                PageKind::Field => &mut field,
                PageKind::Bitmap => &mut bitmap,
            }.get_or_insert_with(|| {
                let mut shape = shape;
                if span.kind == PageKind::Bitmap {
                    shape.params[1] = 6.;
                    shape.fill = [shape.fill[3]; 4];
                    shape.timing[3] = f32::from(use_p3());
                }
                let index = self.shapes.len() as u32;
                self.shapes.push(shape);
                index
            });
            let start = self.vertices.len() as u32;
            self.vertices.extend(span.vertices.iter().map(|v| Vertex { point: [v.x, v.y], index, edge: v.em, normal: [v.u, v.v] }));
            let end = self.vertices.len() as u32;
            let texture = glyph_texture(span.kind, span.page);
            if let Some(last) = self.calls.last_mut() {
                if last.texture == texture && !last.nearest { last.range.end = end; continue; }
            }
            self.calls.push(Call { range: start..end, texture, nearest: false });
        }
    }
}

fn glyph_texture(kind: PageKind, page: u16) -> String {
    match kind {
        PageKind::Field => format!("glyphs:{page}"),
        PageKind::Bitmap => format!("glyphs:bitmap:{page}"),
    }
}

#[derive(Clone, Copy)]
struct TextTexture {
    rect: [f32; 4],
    rgb: Option<[u8; 3]>,
    whole: bool,
}
struct Gif { index: usize, count: usize, delay: f64, due: Instant, source: String }
struct ImageNode { id:u32, root:u32, local:Transform, bounds:WorldBounds }

pub(crate) struct Gpu {
    #[cfg(target_os = "macos")]
    unified_memory: bool,
    device: wgpu::Device, queue: wgpu::Queue, surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    #[cfg(target_os = "macos")]
    layer: Option<Retained<CAMetalLayer>>,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    logged_first_frame: bool,
    pipeline: wgpu::RenderPipeline, scene_layout: wgpu::BindGroupLayout, texture_layout: wgpu::BindGroupLayout,
    multisample_pipeline: wgpu::RenderPipeline, multisample_target: Option<wgpu::TextureView>,
    linear: wgpu::Sampler, bilinear: wgpu::Sampler, nearest: wgpu::Sampler,
    textures: HashMap<String,Picture>, image_keys: HashMap<u32,String>, previous: HashMap<u32,(String,Instant)>,
    image_lods: HashMap<u32,(String,ImageLod)>, near_sources: HashSet<String>,
    gifs: HashMap<u32,Gif>, videos: HashMap<u32,Video>, failures: HashSet<String>, visible_keys: HashSet<String>,
    media: HashMap<u32,Media>, media_last: HashMap<u32,(bool,f64,f64,Instant)>,
    renderer_id: u64,
    supported_color_spaces: wgpu::SurfaceColorSpaces,
    screen_color_profile: bool,
    perf_mode: PerfMode,
    cached_perf_epoch: u64,
    pool: Option<Pool>, bounds: Bounds, batches: Vec<Batch>, cached_revision: u64, cached_structure: u64,
    media_revision: u64, cached_media: u64, start: Instant, last_view: View, camera_changed: Instant,
    board_key: Option<(PathBuf,Option<String>,u64)>, glyph_rebuild_pending: bool, text_pending: bool,
    /// Least recently used board first. Only decoded assets can outlive a binding.
    parked_boards: VecDeque<((PathBuf, String), ParkedBoard)>,
    /// Last opaque canvas backdrop (the header's clear colour). A tick without a header — the first one
    /// after a rebind, before the incoming board's frame lands — keeps it instead of drawing a
    /// transparent hole (macOS) or a black flash (opaque DX12/Linux swapchains).
    backdrop: [f32;4],
    /// Last raster of each text run ("text:{id}:{revision}:{index}:" -> texture key, whole run or the part in
    /// view). A zoom draws it scaled instead of rastering every run at each new scale; `text_more` = some run
    /// still shows an old scale or none yet, so a later frame rasters more within `TEXT_RASTER_BUDGET`;
    /// `text_owed` = a run has no raster at all, so the next frame rasters even while the camera moves.
    text_last: HashMap<String,String>, text_more: bool, text_owed: bool,
    /// Frame log only: how long the last `draw` waited for a drawable (vsync back-pressure, not work).
    pub(crate) acquire_wait: Duration,
    text_rects: HashMap<String,TextTexture>, has_text: bool, text_live: HashSet<String>, native_sides: HashMap<String,u32>, blob_paths: HashMap<String,std::path::PathBuf>, video_frame: bool,
    linked_paths: Arc<BTreeMap<String, PathBuf>>,
    image_nodes: Vec<ImageNode>, image_revision: u64,
    lod_pending: bool,
    /// Stand-ins of arriving pictures are on screen, and when the last frame was drawn.
    arriving: bool, drawn_at: Instant,
    /// MIREF_TIMING only: (images in view, all of them final and nothing queued, media_revision last presented).
    timing: (usize, bool, u64),
    gif_keys: HashSet<String>,
    follower: crate::beat::Follower,
    texture_budget: u64,
    text_mode: TextMode,
    glyphs: Option<Glyphs>,
    cached_glyph_epoch: u64,
    cached_text_fonts: u64,
    #[cfg(target_os = "macos")]
    glyph_sampled: HashSet<String>,
    glyph_oom_logged: bool,
    rebuilds: u64,
}

/// Display P3 conversion applies only on macOS when colour-managed Display P3 output is active.
/// Windows DXGI Bgra8Unorm swapchains are always sRGB.
#[inline]
fn use_p3() -> bool {
    cfg!(target_os = "macos") && !display_values()
}

/// Chooses the wgpu swapchain colour space for `useScreenColorProfile` (`screen_profile`)
/// given the surface's advertised `SurfaceColorSpaces`.
pub(crate) fn choose_surface_color_space(
    screen_profile: bool,
    supported: wgpu::SurfaceColorSpaces,
) -> wgpu::SurfaceColorSpace {
    if screen_profile {
        if supported.contains(wgpu::SurfaceColorSpaces::DISPLAY_P3) {
            wgpu::SurfaceColorSpace::DisplayP3
        } else if supported.contains(wgpu::SurfaceColorSpaces::SRGB) {
            wgpu::SurfaceColorSpace::Srgb
        } else {
            wgpu::SurfaceColorSpace::Auto
        }
    } else if supported.contains(wgpu::SurfaceColorSpaces::SRGB) {
        wgpu::SurfaceColorSpace::Srgb
    } else if supported.contains(wgpu::SurfaceColorSpaces::DISPLAY_P3) {
        wgpu::SurfaceColorSpace::DisplayP3
    } else {
        wgpu::SurfaceColorSpace::Auto
    }
}

/// Applies the explicit `CGColorSpace` to `CAMetalLayer` after `wgpu::Surface::configure`:
/// - `screen_profile == true`: copies the active display's `CGColorSpace` (`CGDisplayCopyColorSpace`).
/// - `screen_profile == false && p3`: tags the layer as Display P3 (`kCGColorSpaceDisplayP3`).
/// - `screen_profile == false && !p3`: tags the layer as standard sRGB (`kCGColorSpaceSRGB`).
#[cfg(target_os = "macos")]
fn apply_macos_layer_colorspace(layer: Option<&CAMetalLayer>, screen_profile: bool, p3: bool) {
    /// Opaque `CGColorSpace`, encoded as objc expects for `setColorspace:` (debug builds verify it).
    #[repr(C)]
    struct CGColorSpaceRef {
        _private: [u8; 0],
    }
    // SAFETY: matches CoreGraphics' `struct CGColorSpace *` encoding.
    unsafe impl objc2::encode::RefEncode for CGColorSpaceRef {
        const ENCODING_REF: objc2::encode::Encoding =
            objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColorSpace", &[]));
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyColorSpace(display: u32) -> *const std::ffi::c_void;
        fn CGColorSpaceCreateWithName(name: *const std::ffi::c_void) -> *const std::ffi::c_void;
        static kCGColorSpaceSRGB: *const std::ffi::c_void;
        static kCGColorSpaceDisplayP3: *const std::ffi::c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const std::ffi::c_void);
    }
    let Some(layer) = layer else { return; };
    // SAFETY: CoreGraphics returns a +1 owned CGColorSpaceRef (or null); CAMetalLayer retains it
    // inside `setColorspace:` so we release our local ownership right after the call.
    unsafe {
        let cs = if screen_profile {
            let display_cs = CGDisplayCopyColorSpace(CGMainDisplayID());
            if !display_cs.is_null() {
                display_cs
            } else {
                CGColorSpaceCreateWithName(kCGColorSpaceDisplayP3)
            }
        } else if p3 {
            CGColorSpaceCreateWithName(kCGColorSpaceDisplayP3)
        } else {
            CGColorSpaceCreateWithName(kCGColorSpaceSRGB)
        };
        if !cs.is_null() {
            let _: () = objc2::msg_send![layer, setColorspace: cs.cast::<CGColorSpaceRef>()];
            CFRelease(cs);
        }
    }
}

/// The app's dark canvas background, opaque: the backdrop before any board frame has arrived.
const DEFAULT_BACKDROP: u32 = 0x181c22ff;

/// Clear colour and layer opacity for one frame. A scene without a header keeps the last opaque
/// backdrop, and the default backdrop is opaque too, so a rebind's first tick cannot punch a
/// transparent hole through the window. An overlay/clear frame (`flags & 4`) stays explicitly
/// transparent and does not replace the retained backdrop.
fn backdrop(header: Option<&Header>, last: &mut [f32;4]) -> ([f32;4], bool) {
    match header {
        Some(header) if header.flags & 4 != 0 => ([0.;4], false),
        Some(header) => { *last = color(header.clear, 1., u32::MAX); (*last, true) }
        None => (*last, true),
    }
}

/// sRGB -> linear sRGB -> linear P3 -> P3 transfer function (when `use_p3()` is true),
/// or direct premultiplied sRGB values. Shader blending stays in encoded gamma space.
pub(crate) fn color(rgba: u32, alpha: f32, tint: u32) -> [f32;4] {
    if !use_p3() {
        let a = (rgba & 255) as f32/255.*alpha*(tint & 255) as f32/255.;
        let c: [f32;3] = std::array::from_fn(|i| ((rgba >> (24-i*8)) & 255) as f32/255.*((tint >> (24-i*8)) & 255) as f32/255.*a);
        return [c[0],c[1],c[2],a];
    }
    let decode = |v: f32| if v <= 0.04045 { v/12.92 } else { ((v+0.055)/1.055).powf(2.4) };
    let encode = |v: f32| if v <= 0.0031308 { v*12.92 } else { 1.055*v.powf(1./2.4)-0.055 };
    let s: [f32;3] = std::array::from_fn(|i| decode(((rgba >> (24-i*8)) & 255) as f32/255.*((tint >> (24-i*8)) & 255) as f32/255.));
    let p = [0.8225929*s[0]+0.177534*s[1],0.0331995*s[0]+0.9667835*s[1],0.0170853*s[0]+0.0723957*s[1]+0.9103015*s[2]];
    let a = (rgba & 255) as f32/255.*alpha*(tint & 255) as f32/255.;
    [encode(p[0])*a,encode(p[1])*a,encode(p[2])*a,a]
}

fn text_rgb(rgba: u32, tint: u32) -> [u8; 3] {
    let (rgba, tint) = (rgba.to_be_bytes(), tint.to_be_bytes());
    std::array::from_fn(|channel| ((u16::from(rgba[channel]) * u16::from(tint[channel]) + 127) / 255) as u8)
}

fn text_scale(world: Transform, dpr: f64) -> f64 {
    world.0[0].hypot(world.0[1]).max(world.0[2].hypot(world.0[3])) * dpr
}

/// Inverse of [`color`]: when the canvas draws in Display P3, files are saved as untagged sRGB.
fn p3_to_srgb(rgb: [u8; 3]) -> [u8; 3] {
    p3_to_srgb_rgb(rgb)
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
struct BackendInit {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    supported_color_spaces: wgpu::SurfaceColorSpaces,
}

#[cfg(target_os = "windows")]
fn init_dx12_backend(target: Option<crate::windows::Surface>) -> Result<BackendInit, String> {
    let modes: &[wgpu::Dx12SwapchainKind] = if target.is_none() {
        &[wgpu::Dx12SwapchainKind::DxgiFromHwnd]
    } else {
        match std::env::var("MIREF_WIN_SWAPCHAIN").ok().as_deref() {
            Some("hwnd") => &[wgpu::Dx12SwapchainKind::DxgiFromHwnd],
            Some("visual") => &[wgpu::Dx12SwapchainKind::DxgiFromVisual],
            // Prefer DirectComposition visual swapchain (supports PreMultiplied alpha for overlay mode
            // and decouples Present from the UI thread's HWND message loop), with automatic fallback to
            // a classic HWND swapchain if DirectComposition configuration fails.
            _ => &[
                wgpu::Dx12SwapchainKind::DxgiFromVisual,
                wgpu::Dx12SwapchainKind::DxgiFromHwnd,
            ],
        }
    };
    let mut last_err = String::from("No DX12 presentation mode succeeded");
    for &kind in modes {
        match try_init_dx12(target, kind) {
            Ok(init) => return Ok(init),
            Err(err) => {
                eprintln!("ref-canvas: DX12 init with {kind:?} failed: {err}");
                last_err = err;
            }
        }
    }
    Err(last_err)
}

#[cfg(target_os = "windows")]
fn try_init_dx12(
    target: Option<crate::windows::Surface>,
    presentation_system: wgpu::Dx12SwapchainKind,
) -> Result<BackendInit, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        backend_options: wgpu::BackendOptions {
            dx12: wgpu::Dx12BackendOptions {
                presentation_system,
                ..Default::default()
            },
            ..Default::default()
        },
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let surface = target.map(|s| {
        let hwnd = std::num::NonZeroIsize::new(s.hwnd).ok_or_else(|| "Windows canvas HWND is null".to_string())?;
        let mut wh = raw_window_handle::Win32WindowHandle::new(hwnd);
        if let Some(hinstance) = std::num::NonZeroIsize::new(s.hinstance) {
            wh.hinstance = Some(hinstance);
        }
        let raw_window_handle = raw_window_handle::RawWindowHandle::Win32(wh);
        let raw_display_handle = raw_window_handle::RawDisplayHandle::Windows(
            raw_window_handle::WindowsDisplayHandle::new(),
        );
        // SAFETY: `s.hwnd` is a live child HWND owned by the shell window, and `Renderer::drop`
        // joins the render thread and drops `Gpu` (and this surface) before the window closes.
        unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display_handle),
                raw_window_handle,
            })
        }
        .map_err(|e| format!("create_surface_unsafe failed: {e}"))
    }).transpose()?;

    let mut fallback = false;
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: surface.as_ref(),
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        ..Default::default()
    })) {
        Ok(adapter) => adapter,
        Err(err) => {
            eprintln!("ref-canvas: no hardware DX12 adapter ({err}); requesting WARP fallback adapter");
            fallback = true;
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: surface.as_ref(),
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .map_err(|e| format!("WARP fallback adapter request failed: {e}"))?
        }
    };

    let request_device = |adapter: &wgpu::Adapter| {
        let mut limits = wgpu::Limits {
            max_immediate_size: std::mem::size_of::<Camera>() as u32,
            ..wgpu::Limits::default()
        };
        if target.is_none() {
            limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d.min(16384);
            limits.max_buffer_size = adapter.limits().max_buffer_size.min(16384 * 16384 * 4);
        }
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("MiRef canvas"),
            required_features: wgpu::Features::IMMEDIATES | wgpu::Features::MAPPABLE_PRIMARY_BUFFERS,
            required_limits: limits,
            ..Default::default()
        }))
    };

    let (adapter, (device, queue)) = match request_device(&adapter) {
        Ok(pair) => (adapter, pair),
        Err(err) if !fallback => {
            eprintln!(
                "ref-canvas: request_device failed on {:?} ({err}); retrying with WARP fallback",
                adapter.get_info().name
            );
            let warp = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: surface.as_ref(),
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .map_err(|e| format!("WARP fallback adapter request failed: {e}"))?;
            let pair = request_device(&warp).map_err(|e| format!("WARP request_device failed: {e}"))?;
            (warp, pair)
        }
        Err(err) => return Err(format!("request_device failed: {err}")),
    };

    let info = adapter.get_info();
    let max_dim = device.limits().max_texture_dimension_2d;
    let (init_w, init_h) = target.map_or((1, 1), |s| (s.width.clamp(1, max_dim), s.height.clamp(1, max_dim)));
    let mut config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        color_space: wgpu::SurfaceColorSpace::Srgb,
        width: init_w,
        height: init_h,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 1,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
    };

    let mut supported_color_spaces = wgpu::SurfaceColorSpaces::empty();
    if let Some(surface) = &surface {
        let caps = surface.get_capabilities(&adapter);
        if !caps.formats.contains(&config.format) {
            return Err(format!("DX12 surface does not support Bgra8Unorm (caps={:?})", caps.formats));
        }
        supported_color_spaces = caps.color_spaces(config.format);
        config.color_space = choose_surface_color_space(screen_color_profile(), supported_color_spaces);
        config.alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            *caps.alpha_modes.first().ok_or("DX12 surface reported no alpha modes")?
        };
        if !caps.present_modes.contains(&config.present_mode) {
            config.present_mode = *caps.present_modes.first().unwrap_or(&wgpu::PresentMode::Fifo);
        }

        let scope_val = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let scope_int = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let scope_oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        surface.configure(&device, &config);
        let err = pollster::block_on(scope_oom.pop())
            .or_else(|| pollster::block_on(scope_int.pop()))
            .or_else(|| pollster::block_on(scope_val.pop()));
        if let Some(err) = err {
            return Err(format!("Surface::configure error: {err}"));
        }
    }

    eprintln!(
        "ref-canvas: initialized adapter={:?} backend={:?} type={:?} driver={:?} swapchain={:?} format={:?} alpha={:?} size={}x{} offscreen={}",
        info.name,
        info.backend,
        info.device_type,
        info.driver,
        presentation_system,
        config.format,
        config.alpha_mode,
        config.width,
        config.height,
        target.is_none(),
    );

    Ok(BackendInit { device, queue, surface, config, supported_color_spaces })
}

#[cfg(target_os = "linux")]
fn init_linux_backend(target: Option<crate::linux::Surface>) -> Result<BackendInit, String> {
    let backends: &[wgpu::Backends] = match std::env::var("MIREF_LINUX_BACKEND").ok().as_deref() {
        Some("vulkan") => &[wgpu::Backends::VULKAN],
        Some("gl" | "gles") => &[wgpu::Backends::GL],
        _ => &[wgpu::Backends::VULKAN, wgpu::Backends::GL],
    };
    let mut last_err = String::from("No Vulkan or GLES backend succeeded");
    for &backend in backends {
        match try_init_linux(target, backend) {
            Ok(init) => return Ok(init),
            Err(err) => {
                eprintln!("ref-canvas: Linux backend {backend:?} init failed: {err}");
                last_err = err;
            }
        }
    }
    Err(last_err)
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct OwnedRawDisplay(raw_window_handle::RawDisplayHandle);

// SAFETY: The shell window keeps the Wayland/X11 display connection alive until after
// `Renderer::drop` joins the render thread and drops `Gpu` (and its wgpu Instance/Surface).
#[cfg(target_os = "linux")]
unsafe impl Send for OwnedRawDisplay {}
#[cfg(target_os = "linux")]
unsafe impl Sync for OwnedRawDisplay {}

#[cfg(target_os = "linux")]
impl raw_window_handle::HasDisplayHandle for OwnedRawDisplay {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(self.0) })
    }
}

#[cfg(target_os = "linux")]
fn try_init_linux(
    target: Option<crate::linux::Surface>,
    backends: wgpu::Backends,
) -> Result<BackendInit, String> {
    let mut desc = match target {
        Some(s) => wgpu::InstanceDescriptor::new_with_display_handle(Box::new(OwnedRawDisplay(
            s.raw_display_handle,
        ))),
        None => wgpu::InstanceDescriptor::new_without_display_handle(),
    };
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc);
    let surface = target.map(|s| {
        // SAFETY: `s` holds live Wayland/X11 handles owned by the shell window, and `Renderer::drop`
        // joins the render thread and drops `Gpu` (and this surface) before the window closes.
        unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(s.raw_display_handle),
                raw_window_handle: s.raw_window_handle,
            })
        }
        .map_err(|e| format!("create_surface_unsafe failed: {e}"))
    }).transpose()?;

    let mut fallback = false;
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: surface.as_ref(),
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        ..Default::default()
    })) {
        Ok(adapter) => adapter,
        Err(err) => {
            eprintln!("ref-canvas: no hardware {backends:?} adapter ({err}); requesting software fallback");
            fallback = true;
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: surface.as_ref(),
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .map_err(|e| format!("Software fallback adapter request failed: {e}"))?
        }
    };

    let request_device = |adapter: &wgpu::Adapter| {
        let mut features = wgpu::Features::IMMEDIATES;
        if adapter.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) {
            features |= wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
        }
        let mut limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        limits.max_immediate_size = std::mem::size_of::<Camera>() as u32;
        if target.is_none() {
            limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d.min(16384);
            limits.max_buffer_size = adapter.limits().max_buffer_size.min(16384 * 16384 * 4);
        }
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("MiRef canvas"),
            required_features: features,
            required_limits: limits,
            ..Default::default()
        }))
    };

    let (adapter, (device, queue)) = match request_device(&adapter) {
        Ok(pair) => (adapter, pair),
        Err(err) if !fallback => {
            eprintln!(
                "ref-canvas: request_device failed on {:?} ({err}); retrying with software fallback",
                adapter.get_info().name
            );
            let sw = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: surface.as_ref(),
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .map_err(|e| format!("Software fallback adapter request failed: {e}"))?;
            let pair = request_device(&sw).map_err(|e| format!("Software request_device failed: {e}"))?;
            (sw, pair)
        }
        Err(err) => return Err(format!("request_device failed: {err}")),
    };

    let info = adapter.get_info();
    let max_dim = device.limits().max_texture_dimension_2d;
    let (init_w, init_h) = target.map_or((1, 1), |s| (s.width.clamp(1, max_dim), s.height.clamp(1, max_dim)));
    let mut config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        color_space: wgpu::SurfaceColorSpace::Srgb,
        width: init_w,
        height: init_h,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 1,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
    };

    let mut supported_color_spaces = wgpu::SurfaceColorSpaces::empty();
    if let Some(surface) = &surface {
        let caps = surface.get_capabilities(&adapter);
        config.format = if caps.formats.contains(&wgpu::TextureFormat::Bgra8Unorm) {
            wgpu::TextureFormat::Bgra8Unorm
        } else if caps.formats.contains(&wgpu::TextureFormat::Rgba8Unorm) {
            wgpu::TextureFormat::Rgba8Unorm
        } else {
            caps.formats
                .iter()
                .copied()
                .find(|f| !f.is_srgb())
                .or_else(|| caps.formats.first().copied())
                .ok_or("Linux surface reported no supported texture formats")?
        };
        supported_color_spaces = caps.color_spaces(config.format);
        config.color_space = choose_surface_color_space(screen_color_profile(), supported_color_spaces);
        config.alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
            wgpu::CompositeAlphaMode::PostMultiplied
        } else if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            *caps.alpha_modes.first().ok_or("Linux surface reported no alpha modes")?
        };
        if !caps.present_modes.contains(&config.present_mode) {
            config.present_mode = *caps.present_modes.first().unwrap_or(&wgpu::PresentMode::Fifo);
        }

        let scope_val = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let scope_int = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let scope_oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        surface.configure(&device, &config);
        let err = pollster::block_on(scope_oom.pop())
            .or_else(|| pollster::block_on(scope_int.pop()))
            .or_else(|| pollster::block_on(scope_val.pop()));
        if let Some(err) = err {
            return Err(format!("Surface::configure error: {err}"));
        }
    }

    eprintln!(
        "ref-canvas: initialized adapter={:?} backend={:?} type={:?} driver={:?} format={:?} alpha={:?} size={}x{} offscreen={}",
        info.name,
        info.backend,
        info.device_type,
        info.driver,
        config.format,
        config.alpha_mode,
        config.width,
        config.height,
        target.is_none(),
    );

    Ok(BackendInit { device, queue, surface, config, supported_color_spaces })
}

impl Gpu {
    pub(crate) fn set_media(&mut self, commands: Vec<Media>) {
        for mut command in commands {
            if let Ok(id) = command.id.parse::<u32>() {
                if command.seek.is_none() {
                    if let Some(prev) = self.media.get(&id) {
                        command.seek = prev.seek;
                    }
                }
                self.media.insert(id, command);
            }
        }
    }
    pub(crate) fn new(target: Option<PlatformSurface<'_>>) -> Result<Self,String> {
        Self::new_for_renderer(target, media::next_renderer_id(), None)
    }
    /// `mailbox` registers this renderer's decode client before the render thread reports readiness.
    /// Without it the pool would first be created inside `update_media`, and a `rebind`/`suspend`
    /// arriving before that tick would be dropped for a renderer the pool has never heard of.
    /// Offscreen exports (and `Gpu::new`) keep `None`: they decode synchronously in their own cache.
    pub(crate) fn new_for_renderer(target: Option<PlatformSurface<'_>>, renderer_id: u64, mailbox: Option<Arc<Mailbox>>) -> Result<Self,String> {
        let initial_screen_profile = target.is_some() && screen_color_profile();
        let initial_perf_mode = if target.is_some() { performance_mode() } else { PerfMode::Memory };
        let initial_perf_epoch = perf_epoch();
        #[cfg(target_os = "macos")]
        let (device, queue, surface, config, supported_color_spaces, layer, unified_memory) = {
            let descriptor = wgpu::InstanceDescriptor { backends: wgpu::Backends::METAL, ..wgpu::InstanceDescriptor::new_without_display_handle() };
            // Headless cache tests can opt into wgpu's noop backend with the wgpu/noop feature.
            #[cfg(test)]
            let descriptor = if target.is_none() { descriptor.with_env() } else { descriptor };
            let instance = wgpu::Instance::new(descriptor);
            // Caller retains the layer for longer than this surface. No NSView is accessed here.
            let surface = target.map(|layer| unsafe { instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(
                layer as *const CAMetalLayer as *mut std::ffi::c_void)) }).transpose().map_err(|e| e.to_string())?;
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: surface.as_ref(), power_preference: wgpu::PowerPreference::LowPower, ..Default::default()
            })).map_err(|e| e.to_string())?;
            let mut limits = wgpu::Limits {
                max_immediate_size: std::mem::size_of::<Camera>() as u32, ..wgpu::Limits::default()
            };
            if target.is_none() {
                limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d.min(16384);
                limits.max_buffer_size = adapter.limits().max_buffer_size.min(16384 * 16384 * 4);
            }
            let (device,queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("MiRef canvas"),
                // Everything is written through shared memory: a blit in a frame costs about 80 MB of driver memory.
                required_features:wgpu::Features::IMMEDIATES|wgpu::Features::MAPPABLE_PRIMARY_BUFFERS,
                required_limits:limits,..Default::default() })).map_err(|e| e.to_string())?;
            let mut config = wgpu::SurfaceConfiguration { usage: wgpu::TextureUsages::RENDER_ATTACHMENT, format: wgpu::TextureFormat::Bgra8Unorm,
                color_space: wgpu::SurfaceColorSpace::Srgb, width:1,height:1,present_mode:wgpu::PresentMode::Fifo,
                // On Metal this only clears `opaque`; Core Animation reads the layer as premultiplied.
                desired_maximum_frame_latency:1,alpha_mode:wgpu::CompositeAlphaMode::PostMultiplied,view_formats:vec![] };
            let mut supported_color_spaces = wgpu::SurfaceColorSpaces::empty();
            if let Some(surface) = &surface {
                let caps = surface.get_capabilities(&adapter);
                if !caps.formats.contains(&config.format) || !caps.alpha_modes.contains(&config.alpha_mode) {
                    return Err("Metal canvas requires BGRA8Unorm and a transparent layer".into());
                }
                supported_color_spaces = caps.color_spaces(config.format);
                config.color_space = choose_surface_color_space(initial_screen_profile || use_p3(), supported_color_spaces);
                surface.configure(&device,&config);
            }
            let unified_memory = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }.is_some_and(|d| d.raw_device().hasUnifiedMemory());
            let layer = target.map(|l| unsafe { Retained::retain(l as *const CAMetalLayer as *mut CAMetalLayer).unwrap() });
            apply_macos_layer_colorspace(layer.as_deref(), initial_screen_profile, use_p3());
            (device, queue, surface, config, supported_color_spaces, layer, unified_memory)
        };
        #[cfg(target_os = "windows")]
        let BackendInit { device, queue, surface, config, supported_color_spaces } = init_dx12_backend(target)?;
        #[cfg(target_os = "linux")]
        let BackendInit { device, queue, surface, config, supported_color_spaces } = init_linux_backend(target)?;

        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label:Some("canvas scene"),entries:&[
            wgpu::BindGroupLayoutEntry { binding:1,visibility:wgpu::ShaderStages::VERTEX_FRAGMENT,ty:wgpu::BindingType::Buffer { ty:wgpu::BufferBindingType::Storage { read_only:true },has_dynamic_offset:false,min_binding_size:None },count:None },
        ] });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label:Some("canvas picture"),entries:&[
            wgpu::BindGroupLayoutEntry { binding:0,visibility:wgpu::ShaderStages::FRAGMENT,ty:wgpu::BindingType::Texture { sample_type:wgpu::TextureSampleType::Float { filterable:true },view_dimension:wgpu::TextureViewDimension::D2,multisampled:false },count:None },
            wgpu::BindGroupLayoutEntry { binding:1,visibility:wgpu::ShaderStages::FRAGMENT,ty:wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),count:None },
        ] });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label:Some("canvas"),bind_group_layouts:&[Some(&scene_layout),Some(&texture_layout)],immediate_size:std::mem::size_of::<Camera>() as u32 });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label:Some("canvas coverage"),source:wgpu::ShaderSource::Wgsl(include_str!("canvas.wgsl").into()) });
        let make_pipeline = |count| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor { label:Some("canvas"),layout:Some(&layout),
            vertex:wgpu::VertexState { module:&shader,entry_point:Some("vs"),compilation_options:Default::default(),buffers:&[Some(wgpu::VertexBufferLayout {
                array_stride:24,step_mode:wgpu::VertexStepMode::Vertex,attributes:&wgpu::vertex_attr_array![0=>Float32x2,1=>Uint32,2=>Float32,3=>Float32x2] })] },
            primitive:wgpu::PrimitiveState::default(),depth_stencil:None,multisample:wgpu::MultisampleState { count, ..Default::default() },
            fragment:Some(wgpu::FragmentState { module:&shader,entry_point:Some("fs"),compilation_options:Default::default(),targets:&[Some(wgpu::ColorTargetState {
                format:config.format,blend:Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),write_mask:wgpu::ColorWrites::ALL })] }),multiview_mask:None,cache:None });
        let (pipeline, multisample_pipeline) = (make_pipeline(1), make_pipeline(PATH_MSAA_SAMPLES));
        let linear = device.create_sampler(&wgpu::SamplerDescriptor { label:Some("canvas trilinear"),mag_filter:wgpu::FilterMode::Linear,min_filter:wgpu::FilterMode::Linear,
            mipmap_filter:wgpu::MipmapFilterMode::Linear,anisotropy_clamp:8,..Default::default() });
        let bilinear = device.create_sampler(&wgpu::SamplerDescriptor { label:Some("canvas bilinear"),mag_filter:wgpu::FilterMode::Linear,min_filter:wgpu::FilterMode::Linear,
            mipmap_filter:wgpu::MipmapFilterMode::Nearest,anisotropy_clamp:1,..Default::default() });
        let nearest = device.create_sampler(&wgpu::SamplerDescriptor { label:Some("canvas nearest"),..Default::default() });
        let glyphs = surface.is_none().then(|| Glyphs::new(None));
        let initial_text_mode = text_mode_for(surface.is_some());
        let pool = mailbox.map(|mailbox| Pool::new_for(renderer_id, mailbox, 0));
        let mut gpu = Self {
            #[cfg(target_os = "macos")]
            unified_memory,
            device, queue, surface, config,
            #[cfg(target_os = "macos")]
            layer,
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            logged_first_frame: false,
            pipeline, scene_layout, texture_layout, linear, bilinear, nearest,
            multisample_pipeline, multisample_target: None,
            textures:HashMap::new(),image_keys:HashMap::new(),previous:HashMap::new(),gifs:HashMap::new(),videos:HashMap::new(),failures:HashSet::new(),visible_keys:HashSet::new(),media:HashMap::new(),media_last:HashMap::new(),renderer_id,
            image_lods: HashMap::new(), near_sources: HashSet::new(),
            supported_color_spaces,
            screen_color_profile: initial_screen_profile,
            perf_mode: initial_perf_mode,
            cached_perf_epoch: initial_perf_epoch,
            pool,
            bounds:Bounds::default(),batches:vec![],cached_revision:u64::MAX,cached_structure:u64::MAX,media_revision:0,cached_media:u64::MAX,start:Instant::now(),
            linked_paths: Arc::default(),
            last_view:View::default(),camera_changed:Instant::now(),backdrop:color(DEFAULT_BACKDROP,1.,u32::MAX),board_key:None,glyph_rebuild_pending:false,text_pending:false,text_last:HashMap::new(),text_more:false,text_owed:false,acquire_wait:Duration::ZERO,text_rects:HashMap::new(),text_live:HashSet::new(),native_sides:HashMap::new(),blob_paths:HashMap::new(),video_frame:false,has_text:false,image_nodes:vec![],image_revision:u64::MAX,lod_pending:false,arriving:false,drawn_at:Instant::now(),timing:(0,false,u64::MAX),gif_keys:HashSet::new(),follower:Default::default(),texture_budget:TEXTURE_BUDGET,
            parked_boards: VecDeque::new(),
            text_mode: initial_text_mode, glyphs, cached_glyph_epoch: u64::MAX,
            cached_text_fonts: ref_text::font_epoch(),
            #[cfg(target_os = "macos")]
            glyph_sampled: HashSet::new(),
            glyph_oom_logged: false,
            rebuilds: 0,
        };
        gpu.upload("".into(),Pixels { width:1,height:1,bytes:vec![255;4],mips:Vec::new() });
        Ok(gpu)
    }
    pub(crate) fn text_mode(&self) -> TextMode { self.text_mode }
    fn clear_text_rasters(&mut self) {
        self.textures.retain(|k, _| !k.starts_with("text:"));
        self.text_rects.clear();
        self.text_last.clear();
        self.text_live.clear();
        self.text_more = false;
    }
    fn sync_raster_fonts(&mut self) {
        if self.text_mode != TextMode::Raster { return; }
        let epoch = ref_text::font_epoch();
        if epoch != self.cached_text_fonts {
            self.cached_text_fonts = epoch;
            self.clear_text_rasters();
            self.cached_revision = u64::MAX;
            self.media_revision = self.media_revision.wrapping_add(1);
        }
    }
    pub(crate) fn set_text_mode(&mut self, mode: TextMode) {
        let mode = resolve_set_text_mode(
            self.text_mode,
            mode,
            env_text_mode(),
            self.surface.is_some(),
            rust_text(),
            self.glyph_oom_logged,
        );
        if self.text_mode == mode { return; }
        self.text_mode = mode;
        self.cached_revision = u64::MAX;
        self.cached_glyph_epoch = u64::MAX;
        match mode {
            TextMode::Raster => {
                if let Some(glyphs) = &mut self.glyphs { glyphs.reset(); }
                self.textures.retain(|k, _| !k.starts_with("glyphs:"));
                #[cfg(target_os = "macos")]
                self.glyph_sampled.clear();
            }
            TextMode::Field => self.clear_text_rasters(),
        }
    }
    pub(crate) fn set_texture_budget(&mut self, bytes: u64) {
        let clamped = bytes.clamp(MIN_TEXTURE_BUDGET, MAX_TEXTURE_BUDGET);
        if self.texture_budget == clamped { return; }
        self.texture_budget = clamped;
        self.trim_textures(None, 0);
    }
    pub(crate) fn performance_mode(&self) -> PerfMode {
        self.perf_mode
    }
    pub(crate) fn set_performance_mode(&mut self, mode: PerfMode) -> bool {
        let mode = mode.desktop_mode();
        if self.perf_mode == mode { return false; }
        self.perf_mode = mode;
        self.image_lods.clear();
        self.cached_revision = u64::MAX;
        self.media_revision = self.media_revision.wrapping_add(1);
        true
    }
    pub(crate) fn screen_color_profile(&self) -> bool {
        self.screen_color_profile
    }
    pub(crate) fn set_screen_color_profile(&mut self, on: bool) -> bool {
        if self.screen_color_profile == on { return false; }
        self.screen_color_profile = on;
        self.config.color_space = choose_surface_color_space(on || use_p3(), self.supported_color_spaces);
        if let Some(surface) = &self.surface {
            surface.configure(&self.device, &self.config);
        }
        #[cfg(target_os = "macos")]
        apply_macos_layer_colorspace(self.layer.as_deref(), on, use_p3());
        self.cached_revision = u64::MAX;
        true
    }
    /// Syncs live surface renderers when `ref_canvas::configure_perf` updates global settings.
    pub(crate) fn sync_global_perf(&mut self) -> bool {
        if self.surface.is_none() { return false; }
        let epoch = perf_epoch();
        if epoch == self.cached_perf_epoch { return false; }
        self.cached_perf_epoch = epoch;
        let mut changed = false;
        changed |= self.set_performance_mode(performance_mode());
        changed |= self.set_screen_color_profile(screen_color_profile());
        changed
    }
    pub(crate) fn set_bounds(&mut self, bounds: Bounds) -> bool {
        if self.bounds.width == bounds.width && self.bounds.height == bounds.height && self.bounds.dpr == bounds.dpr { return false; }
        self.bounds = bounds;
        let limit = self.device.limits().max_texture_dimension_2d;
        self.config.width = (bounds.width*bounds.dpr).round().clamp(1.,limit as f64) as u32;
        self.config.height = (bounds.height*bounds.dpr).round().clamp(1.,limit as f64) as u32;
        if let Some(surface) = &self.surface {
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            eprintln!(
                "ref-canvas: surface configure {}x{} (logical {:.1}x{:.1}, dpr={:.2})",
                self.config.width, self.config.height, bounds.width, bounds.height, bounds.dpr
            );
            surface.configure(&self.device,&self.config);
        }
        #[cfg(target_os = "macos")]
        if let Some(layer) = &self.layer {
            layer.setContentsScale(bounds.dpr);
            layer.setMaximumDrawableCount(2);
            apply_macos_layer_colorspace(Some(layer), self.screen_color_profile, use_p3());
        }
        self.cached_revision = u64::MAX;
        true
    }
    /// On macOS unified memory the CPU writes the texture directly, so no GPU copy is scheduled.
    #[cfg(target_os = "macos")]
    fn shared_texture(&self, pixels: &Pixels, descriptor: &wgpu::TextureDescriptor<'_>) -> Option<(wgpu::Texture,RawTexture)> {
        if !self.unified_memory { return None; }
        let hal_device = unsafe { self.device.as_hal::<wgpu::hal::api::Metal>() }?;
        let raw_descriptor = unsafe { MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,pixels.width as usize,pixels.height as usize,false) };
        unsafe { raw_descriptor.setMipmapLevelCount(descriptor.mip_level_count as usize); }
        raw_descriptor.setStorageMode(MTLStorageMode::Shared);
        raw_descriptor.setUsage(MTLTextureUsage::ShaderRead);
        let raw = hal_device.raw_device().newTextureWithDescriptor(&raw_descriptor)?;
        for (level,part) in std::iter::once(pixels).chain(&pixels.mips).enumerate() { replace_level(&raw,level,part); }
        let extent = wgpu::hal::CopyExtent { width:pixels.width,height:pixels.height,depth:1 };
        let hal_texture = unsafe { wgpu::hal::metal::Device::texture_from_raw(raw.clone(),descriptor.format,MTLTextureType::Type2D,1,descriptor.mip_level_count,extent,None) };
        drop(hal_device);
        // The texture is fully written above, so wgpu has nothing to clear.
        let texture = unsafe { self.device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal_texture,descriptor,wgpu::TextureUses::RESOURCE) };
        Some((texture,raw))
    }
    #[cfg(not(target_os = "macos"))]
    fn shared_texture(&self, _pixels: &Pixels, _descriptor: &wgpu::TextureDescriptor<'_>) -> Option<(wgpu::Texture,RawTexture)> {
        None
    }
    #[cfg(target_os = "macos")]
    fn shared_glyph_page(&self, zeros: &[u8], descriptor: &wgpu::TextureDescriptor<'_>) -> Option<(wgpu::Texture,RawTexture)> {
        let hal_device = unsafe { self.device.as_hal::<wgpu::hal::api::Metal>() }?;
        let size = descriptor.size.width;
        let raw_descriptor = unsafe { MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,size as usize,size as usize,false) };
        raw_descriptor.setStorageMode(MTLStorageMode::Shared);
        raw_descriptor.setUsage(MTLTextureUsage::ShaderRead);
        let raw = hal_device.raw_device().newTextureWithDescriptor(&raw_descriptor)?;
        replace_rect(&raw,0,0,size,size,zeros);
        let extent = wgpu::hal::CopyExtent { width:size,height:size,depth:1 };
        let hal_texture = unsafe { wgpu::hal::metal::Device::texture_from_raw(raw.clone(),descriptor.format,MTLTextureType::Type2D,1,1,extent,None) };
        drop(hal_device);
        let texture = unsafe { self.device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal_texture,descriptor,wgpu::TextureUses::RESOURCE) };
        Some((texture,raw))
    }
    fn create_glyph_page(&mut self, kind: PageKind, key: &str) -> bool {
        if self.textures.contains_key(key) { return true; }
        let size = kind.size();
        let bytes = u64::from(size) * u64::from(size) * 4;
        if !self.parked_boards.is_empty() {
            self.trim_textures(None, bytes);
        }
        let zeros = vec![0u8; bytes as usize];
        let descriptor = wgpu::TextureDescriptor { label:Some("canvas glyph page"),size:wgpu::Extent3d { width:size,height:size,depth_or_array_layers:1 },
            mip_level_count:1,sample_count:1,dimension:wgpu::TextureDimension::D2,format:wgpu::TextureFormat::Bgra8Unorm,
            usage:wgpu::TextureUsages::TEXTURE_BINDING|wgpu::TextureUsages::COPY_DST,view_formats:&[] };
        #[cfg(target_os = "macos")]
        let (texture, raw) = if self.unified_memory {
            let Some((texture, raw)) = self.shared_glyph_page(&zeros, &descriptor) else { return false; };
            (texture, Some(raw))
        } else {
            let scope_oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let texture = self.device.create_texture(&descriptor);
            if pollster::block_on(scope_oom.pop()).is_some() { return false; }
            self.queue.write_texture(wgpu::TexelCopyTextureInfo { texture:&texture,mip_level:0,origin:wgpu::Origin3d::ZERO,aspect:wgpu::TextureAspect::All },
                &zeros,wgpu::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(size*4),rows_per_image:Some(size) },
                descriptor.size);
            (texture, None)
        };
        #[cfg(not(target_os = "macos"))]
        let texture = {
            let scope_oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let texture = self.device.create_texture(&descriptor);
            if pollster::block_on(scope_oom.pop()).is_some() { return false; }
            self.queue.write_texture(wgpu::TexelCopyTextureInfo { texture:&texture,mip_level:0,origin:wgpu::Origin3d::ZERO,aspect:wgpu::TextureAspect::All },
                &zeros,wgpu::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(size*4),rows_per_image:Some(size) },
                descriptor.size);
            texture
        };
        let view = texture.create_view(&Default::default());
        let bind = |sampler: &wgpu::Sampler| self.device.create_bind_group(&wgpu::BindGroupDescriptor { label:Some("canvas glyph page"),layout:&self.texture_layout,entries:&[
            wgpu::BindGroupEntry { binding:0,resource:wgpu::BindingResource::TextureView(&view) },wgpu::BindGroupEntry { binding:1,resource:wgpu::BindingResource::Sampler(sampler) },
        ] });
        let picture = Picture {
            linear:bind(&self.bilinear),nearest:bind(&self.nearest),bytes,side:size,born:-1.,touched:Instant::now(),delay:0.,frame_count:1,_texture:texture,
            #[cfg(target_os = "macos")]
            raw,
        };
        self.textures.insert(key.to_owned(), picture);
        true
    }
    fn write_glyph_upload(&mut self, mut upload: Upload, _polled: &mut bool) -> bool {
        if upload.width == 0 || upload.height == 0 { return true; }
        let key = glyph_texture(upload.kind, upload.page);
        if !self.create_glyph_page(upload.kind, &key) { return false; }
        rgba_to_bgra(&mut upload.rgba);
        #[cfg(target_os = "macos")]
        if self.textures[&key].raw.is_some() {
            if !*_polled && self.glyph_sampled.contains(&key) {
                let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
                self.glyph_sampled.clear();
                *_polled = true;
            }
            let picture = self.textures.get_mut(&key).unwrap();
            picture.touched = Instant::now();
            replace_rect(picture.raw.as_ref().unwrap(),u32::from(upload.x),u32::from(upload.y),u32::from(upload.width),u32::from(upload.height),&upload.rgba);
            return true;
        }
        let picture = self.textures.get_mut(&key).unwrap();
        picture.touched = Instant::now();
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture:&picture._texture,mip_level:0,origin:wgpu::Origin3d { x:u32::from(upload.x),y:u32::from(upload.y),z:0 },aspect:wgpu::TextureAspect::All },
            &upload.rgba,
            wgpu::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(u32::from(upload.width)*4),rows_per_image:Some(u32::from(upload.height)) },
            wgpu::Extent3d { width:u32::from(upload.width),height:u32::from(upload.height),depth_or_array_layers:1 },
        );
        true
    }
    fn fallback_to_raster_on_oom(&mut self) {
        if !self.glyph_oom_logged {
            self.glyph_oom_logged = true;
            eprintln!("ref-canvas: glyph atlas page allocation failed; falling back to raster mode");
        }
        self.text_mode = TextMode::Raster;
        if let Some(glyphs) = &mut self.glyphs { glyphs.reset(); }
        self.textures.retain(|k, _| !k.starts_with("glyphs:"));
        #[cfg(target_os = "macos")]
        self.glyph_sampled.clear();
        self.cached_revision = u64::MAX;
        self.cached_glyph_epoch = u64::MAX;
    }
    fn upload_glyphs(&mut self) -> bool {
        if self.text_mode != TextMode::Field { return true; }
        let Some(glyphs) = &mut self.glyphs else { return true; };
        let uploads = glyphs.take_uploads();
        if uploads.is_empty() { return true; }
        let _span = crate::timing::frame::span("c.glyph_upload");
        let mut polled = false;
        for upload in uploads {
            if !self.write_glyph_upload(upload, &mut polled) {
                self.fallback_to_raster_on_oom();
                return false;
            }
        }
        true
    }
    fn upload(&mut self, key: String, pixels: Pixels) {
        let _span = crate::timing::frame::span("c.upload");
        if key.starts_with("video:") {
            if let Some(picture) = self.textures.get_mut(&key).filter(|p| p._texture.width() == pixels.width && p._texture.height() == pixels.height) {
                picture.touched = Instant::now();
                self.video_frame = true;
                let texture = &picture._texture;
                #[cfg(target_os = "macos")]
                if let Some(raw) = &picture.raw {
                    // The last frame may still be sampling this texture.
                    let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
                    replace_level(raw,0,&pixels);
                    return;
                }
                self.queue.write_texture(texture.as_image_copy(),&pixels.bytes,wgpu::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(pixels.width*4),rows_per_image:Some(pixels.height) },texture.size());
                return;
            }
        }
        let required = std::iter::once(&pixels).chain(&pixels.mips).map(|p| p.bytes.len() as u64).sum::<u64>();
        self.trim_textures(Some(&key), required);
        let levels = 1+pixels.mips.len() as u32;
        let descriptor = wgpu::TextureDescriptor { label:Some("canvas P3 picture"),size:wgpu::Extent3d { width:pixels.width,height:pixels.height,depth_or_array_layers:1 },
            mip_level_count:levels,sample_count:1,dimension:wgpu::TextureDimension::D2,format:wgpu::TextureFormat::Bgra8Unorm,
            usage:wgpu::TextureUsages::TEXTURE_BINDING|wgpu::TextureUsages::COPY_DST,view_formats:&[] };
        let (texture, _raw) = match self.shared_texture(&pixels,&descriptor) {
            Some((texture,raw)) => (texture,Some(raw)),
            None => {
                let texture = self.device.create_texture(&descriptor);
                for (level,part) in std::iter::once(&pixels).chain(&pixels.mips).enumerate() {
                    self.queue.write_texture(wgpu::TexelCopyTextureInfo { texture:&texture,mip_level:level as u32,origin:wgpu::Origin3d::ZERO,aspect:wgpu::TextureAspect::All },&part.bytes,
                        wgpu::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(part.width*4),rows_per_image:Some(part.height) },wgpu::Extent3d { width:part.width,height:part.height,depth_or_array_layers:1 });
                }
                (texture,None)
            }
        };
        let view = texture.create_view(&Default::default());
        let bind = |sampler: &wgpu::Sampler| self.device.create_bind_group(&wgpu::BindGroupDescriptor { label:Some("canvas picture"),layout:&self.texture_layout,entries:&[
            wgpu::BindGroupEntry { binding:0,resource:wgpu::BindingResource::TextureView(&view) },wgpu::BindGroupEntry { binding:1,resource:wgpu::BindingResource::Sampler(sampler) },
        ] });
        let picture = Picture {
            linear:bind(&self.linear),nearest:bind(&self.nearest),bytes:required,
            side:pixels.width.max(pixels.height),born:self.start.elapsed().as_secs_f32(),touched:Instant::now(),delay:0.1,frame_count:1,_texture:texture,
            #[cfg(target_os = "macos")]
            raw: _raw,
        };
        self.visible_keys.insert(key.clone());
        self.textures.insert(key,picture);
        self.media_revision = self.media_revision.wrapping_add(1);
    }

    fn cache_preview(&mut self, decoded_key: &str, pixels: &Pixels) {
        // Keep one preview per asset. For animations it is the first frame.
        if !decoded_key.ends_with("#0") && !decoded_key.starts_with("poster:") { return; }
        let key = format!("preview:{}", key_source(decoded_key));
        if !self.textures.contains_key(&key) {
            if let Some(preview) = pixels.thumbnail() {
                self.upload(key.clone(), preview);
                self.textures.get_mut(&key).unwrap().born = -1.;
            }
        }
    }

    fn cached_first_frames(&self) -> HashMap<String, (u32, String)> {
        let mut cached = HashMap::new();
        for (key, picture) in &self.textures {
            if !key.ends_with("#0") { continue; }
            let source = picture_of(key_source(key));
            if let Some((side, best)) = cached.get_mut(source) {
                if picture.side > *side { (*side, *best) = (picture.side, key.clone()); }
            } else {
                cached.insert(source.to_owned(), (picture.side, key.clone()));
            }
        }
        cached
    }
    /// Drops the canvas cache: per-board textures (keeping glyph pages in field mode), media players,
    /// decode records, batches and text rasters. Media commands and the binding are left to the caller.
    fn clear_canvas_state(&mut self, drop_glyphs: bool) {
        self.native_sides.clear();
        self.blob_paths.clear();
        self.linked_paths = Arc::default();
        self.image_keys.clear();
        self.image_lods.clear();
        self.near_sources.clear();
        self.previous.clear();
        self.gifs.clear();
        self.gif_keys.clear();
        self.videos.clear();
        self.failures.clear();
        self.visible_keys.clear();
        self.text_rects.clear();
        self.text_last.clear();
        self.text_live.clear();
        self.image_nodes.clear();
        self.batches.clear();
        self.text_pending = false;
        self.text_more = false;
        self.text_owed = false;
        self.lod_pending = false;
        self.video_frame = false;
        self.has_text = false;
        self.cached_revision = u64::MAX;
        self.cached_structure = u64::MAX;
        self.cached_media = u64::MAX;
        self.image_revision = u64::MAX;
        if drop_glyphs {
            if let Some(glyphs) = &mut self.glyphs {
                glyphs.reset();
            }
            self.cached_glyph_epoch = u64::MAX;
            #[cfg(target_os = "macos")]
            self.glyph_sampled.clear();
            self.textures.retain(|key, _| key.is_empty());
            self.multisample_target = None;
        } else {
            let keep_glyphs = self.text_mode == TextMode::Field;
            self.textures.retain(|key, _| key.is_empty() || (keep_glyphs && key.starts_with("glyphs:")));
        }
        self.media_revision = self.media_revision.wrapping_add(1);
    }
    fn clear_board_state(&mut self, binding_gen: u64, drop_glyphs: bool) {
        self.clear_canvas_state(drop_glyphs);
        self.media.clear();
        self.media_last.clear();
        if let Some(pool) = &self.pool {
            pool.rebind(binding_gen);
        }
        self.board_key = None;
    }
    fn parked_bytes(&self) -> u64 {
        self.parked_boards.iter().map(|(_, board)| board.bytes).sum()
    }
    fn drop_stale_text_rasters(&mut self, replacing: Option<&str>) -> u64 {
        let mut freed = 0;
        // Invisible text rasters belong to a superseded layout or zoom and can be rebuilt on demand.
        self.textures.retain(|key, picture| {
            if key.starts_with("text:") && Some(key.as_str()) != replacing
                && !self.visible_keys.contains(key) && !self.text_live.contains(key)
            {
                self.text_rects.remove(key);
                freed += picture.bytes;
                false
            } else {
                true
            }
        });
        freed
    }

    fn trim_textures(&mut self, replacing: Option<&str>, required: u64) {
        let budget = self.texture_budget;
        let active: u64 = self.textures.iter()
            .filter(|(key, _)| Some(key.as_str()) != replacing)
            .map(|(_, picture)| picture.bytes).sum();
        let mut total = active + self.parked_bytes() + required;
        if total <= budget { return; }
        total -= self.drop_stale_text_rasters(replacing);
        if total <= budget { return; }

        // Start with parked and fully off-screen textures, then trim the viewport margin.
        // At each distance, keep inexpensive previews longer than full textures.
        let mut candidates = Vec::new();
        for (index, (_, board)) in self.parked_boards.iter().enumerate() {
            candidates.extend(board.textures.iter().map(|(key, picture)| {
                (false, key.starts_with("preview:"), picture.touched, Some(index), key.clone())
            }));
        }
        candidates.extend(self.textures.iter().filter(|(key, _)| {
            !key.is_empty() && !key.starts_with("glyphs:") && Some(key.as_str()) != replacing
                && !self.visible_keys.contains(*key) && !self.text_live.contains(*key)
        }).map(|(key, picture)| {
            (self.near_sources.contains(key_source(key)), key.starts_with("preview:"), picture.touched, None, key.clone())
        }));
        candidates.sort_unstable();

        let mut trimmed_boards = HashSet::new();
        for (_, _, _, parked, key) in candidates {
            if total <= budget { break; }
            if let Some(index) = parked {
                let board = &mut self.parked_boards[index].1;
                let bytes = board.textures.remove(&key).unwrap().bytes;
                board.bytes -= bytes;
                total -= bytes;
                trimmed_boards.insert(index);
            } else {
                total -= self.textures.remove(&key).unwrap().bytes;
                self.text_rects.remove(&key);
                self.gif_keys.remove(&key);
                self.media_revision = self.media_revision.wrapping_add(1);
            }
        }
        for index in trimmed_boards {
            let board = &mut self.parked_boards[index].1;
            let sources: HashSet<_> = board.textures.keys().map(|key| key_source(key)).collect();
            board.native_sides.retain(|source, _| sources.contains(source.as_str()));
        }
        self.parked_boards.retain(|(_, board)| !board.textures.is_empty());
    }

    fn park_current_board(&mut self) {
        if let Some((root, Some(board), _)) = self.board_key.take() {
            let textures: HashMap<_, _> = self.textures.extract_if(|key, picture| {
                let keep = !key.is_empty() && !["glyphs:", "text:", "video:", "export:"]
                    .iter().any(|prefix| key.starts_with(prefix));
                if keep { picture.born = -1.; }
                keep
            }).collect();
            if !textures.is_empty() {
                let sources: HashSet<_> = textures.keys().map(|key| key_source(key)).collect();
                let native_sides = self.native_sides.extract_if(|source, _| sources.contains(source.as_str())).collect();
                if let Some((_, cached)) = self.parked_boards.iter_mut()
                    .find(|((cached_root, cached_id), _)| *cached_root == root && *cached_id == board)
                {
                    cached.textures.extend(textures);
                    cached.bytes = cached.textures.values().map(|p| p.bytes).sum();
                    cached.native_sides.extend(native_sides);
                } else {
                    let bytes = textures.values().map(|p| p.bytes).sum();
                    self.parked_boards.push_back(((root, board), ParkedBoard { textures, native_sides, bytes }));
                }
            }
        }
    }

    /// Drops binding-local state and keeps decoded images available for the next visit to this tab.
    pub(crate) fn park(&mut self, binding_gen: u64) {
        self.park_current_board();
        self.clear_board_state(binding_gen, false);
        self.glyph_rebuild_pending = false;
        self.trim_textures(None, 0);
        self.multisample_target = None;
        let _ = self.device.poll(wgpu::PollType::Poll);
    }
    /// Starts a fresh binding and restores any textures previously parked for this board.
    pub(crate) fn rebind(&mut self, board: &Board) {
        self.park_current_board();
        self.clear_board_state(board.binding_gen, false);
        let index = self.parked_boards.iter().position(|((root, id), _)| {
            *root == board.root && board.board.as_ref() == Some(id)
        });
        let cached = index.and_then(|index| self.parked_boards.remove(index)).map(|(_, cached)| cached);
        // Reserve room for the incoming board before its first scene marks textures visible.
        self.trim_textures(None, cached.as_ref().map_or(0, |cached| cached.bytes));
        if let Some(cached) = cached {
            self.textures.extend(cached.textures);
            self.native_sides = cached.native_sides;
        }
        self.board_key = Some((board.root.clone(), board.board.clone(), board.binding_gen));
        self.glyph_rebuild_pending = true;
    }
    /// Suspends live rendering for hidden/minimized hosts, draining textures, glyph pages, media and decodes.
    pub(crate) fn suspend(&mut self, binding_gen: u64) {
        self.parked_boards.clear();
        self.clear_board_state(binding_gen, true);
        self.glyph_rebuild_pending = false;
        self.release_idle();
    }
    pub(crate) fn update_media(&mut self, scene: &Scene, board: &Board, mailbox: Arc<Mailbox>) -> (bool, Vec<MediaProgress>) {
        let _span = crate::timing::frame::span("c.media");
        // Surface renderers own their pool from construction (see `new_for_renderer`), so a rebind or
        // suspend can never arrive before the pool has heard of this renderer. This fallback only
        // serves offscreen/test GPUs, which no host rebinds.
        if self.pool.is_none() { self.pool = Some(Pool::new_for(self.renderer_id, mailbox.clone(), board.binding_gen)); }
        let board_key = (board.root.clone(), board.board.clone(), board.binding_gen);
        let mut glyph_epoch_changed = false;
        let board_changed = self.board_key.as_ref() != Some(&board_key);
        if board_changed {
            self.rebind(board);
        }
        if !Arc::ptr_eq(&self.linked_paths, &board.linked_paths) {
            if self.linked_paths != board.linked_paths {
                let changed = |hash: &str| self.linked_paths.get(hash) != board.linked_paths.get(hash);
                self.blob_paths.retain(|hash, _| !changed(hash));
                self.failures.retain(|key| !changed(key_source(key)));
                // Rebuild the decode queue using the current authority and scene.
                self.pool.as_ref().unwrap().schedule(board.binding_gen, Vec::new());
            }
            self.linked_paths = board.linked_paths.clone();
        }
        if std::mem::take(&mut self.glyph_rebuild_pending) {
            if self.text_mode == TextMode::Field {
                if let Some(glyphs) = &mut self.glyphs {
                    glyph_epoch_changed = glyphs.begin_rebuild(|id, rev| {
                        scene.nodes.get(&id).is_some_and(|e| matches!(e.content, Content::Text(_)) && e.revision == rev)
                    });
                }
            }
        }
        let before = self.media_revision;
        self.sync_raster_fonts();
        if self.text_mode == TextMode::Field {
            if self.glyphs.is_none() { self.glyphs = Some(Glyphs::new(Some(mailbox.clone()))); }
            let received = self.glyphs.as_mut().is_some_and(|g| g.receive());
            let stale_epoch = self.glyphs.as_ref().is_some_and(|g| g.epoch() != self.cached_glyph_epoch);
            if glyph_epoch_changed || received || stale_epoch {
                self.media_revision = self.media_revision.wrapping_add(1);
            }
        }
        let viewport = WorldBounds::rect(0.,0.,self.bounds.width,self.bounds.height);
        let margin = viewport_margin(viewport);
        let content_changed = self.image_revision != scene.content_revision;
        if content_changed {
            self.image_nodes.clear();
            let mut tree: HashMap<u32,(u32,Transform,bool)> = HashMap::new();
            for &id in scene.draw_order() {
                let entry = &scene.nodes[&id]; let node = &entry.node;
                let (root,local,visible) = if node.parent == 0 { (id,Transform::IDENTITY,node.visible && node.alpha > 0.) }
                    else if scene.camera == Some(id) { (id,Transform::IDENTITY,scene.world(id).is_some_and(|(_,alpha,_)| alpha > 0.)) }
                    else if let Some(&(root,parent,visible)) = tree.get(&node.parent) { (root,parent.then(node.transform),visible && node.visible && node.alpha > 0.) }
                    else { continue; };
                tree.insert(id,(root,local,visible));
                if visible { if let Content::Image(image) = &entry.content {
                    self.image_nodes.push(ImageNode { id,root,local,bounds:WorldBounds::rect(0.,0.,image.size[0] as f64,image.size[1] as f64).transformed(local) });
                } }
            }
            self.image_revision = scene.content_revision;
        }
        let mut root_views: HashMap<u32,(Transform,WorldBounds)> = HashMap::new();
        for root in scene.roots().iter().copied().chain(scene.camera) {
            let camera = scene.world(root).map_or(Transform::IDENTITY,|world| world.0);
            root_views.insert(root,(camera,margin.transformed(camera.inverse().unwrap_or(Transform::IDENTITY))));
        }
        let mut visible = Vec::new();
        let mut looks_left = LOOKS_PER_FRAME;
        self.near_sources.clear();
        self.visible_keys.clear();
        self.visible_keys.extend(self.text_live.iter().cloned());
        for node in &self.image_nodes {
            let id = node.id;
            let (camera,local_view) = root_views[&node.root];
            if !node.bounds.intersects(local_view) { continue; }
            let entry = &scene.nodes[&id];
            let Content::Image(image) = &entry.content else { continue; };
            let world = camera.then(node.local);
            let bounds = node.bounds.transformed(camera);
            let proximity = viewport_proximity(bounds, viewport, margin);
            if proximity == ViewportProximity::Offscreen { continue; }
            if image.source_kind == 0 {
                if image.media == 2 {
                    self.near_sources.insert(format!("video:{id}"));
                    self.near_sources.insert(format!("poster:{}", image.source));
                } else if !self.near_sources.contains(&image.source) {
                    self.near_sources.insert(image.source.clone());
                }
            }
            if proximity == ViewportProximity::Near { continue; }
            // Protect on-screen fallbacks before any decode or video upload can trim the cache.
            if let Some(key) = self.image_keys.get(&id) {
                if self.textures.contains_key(key) { self.visible_keys.insert(key.clone()); }
            }
            if let Some((key, since)) = self.previous.get(&id) {
                if since.elapsed() < Duration::from_millis(120) { self.visible_keys.insert(key.clone()); }
            }
            let preview = if image.media == 2 {
                format!("preview:poster:{}", image.source)
            } else {
                format!("preview:{}", image.source)
            };
            if let Some(picture) = self.textures.get_mut(&preview) {
                picture.touched = Instant::now();
                self.visible_keys.insert(preview);
            }
            let w = (bounds.max[0]-bounds.min[0])*self.bounds.dpr;
            let h = (bounds.max[1]-bounds.min[1])*self.bounds.dpr;
            visible.push((id,image,world,w,h,w*h));
        }
        visible.sort_unstable_by(|a,b| b.5.total_cmp(&a.5));
        // Only the camera or the window counts as motion: drags, selection and sync packets keep text sharp.
        let view = View::of(scene,self.bounds);
        let moving = view != self.last_view;
        if moving { self.camera_changed = Instant::now(); self.last_view = view; self.text_pending = self.has_text; }
        if self.text_mode == TextMode::Field {
            if self.text_pending && self.camera_changed.elapsed() >= Duration::from_millis(180) {
                self.text_pending = false; self.video_frame = true;
            }
        } else if self.text_owed || ((self.text_pending || self.text_more) && self.camera_changed.elapsed() >= Duration::from_millis(180)) {
            self.cached_revision = u64::MAX; self.text_pending = false; self.text_more = false; self.text_owed = false; self.media_revision += 1;
        }
        let upload_start = Instant::now();
        // Uploads get more of a still frame, so a board fills in quickly without hurting a pan.
        let upload_budget = Duration::from_millis(if self.camera_changed.elapsed() < Duration::from_millis(180) { 4 } else { 12 });
        loop {
            let Some(decoded) = self.pool.as_ref().unwrap().receive(board.binding_gen) else { break; };
            if decoded.binding_gen != board.binding_gen || decoded.renderer_id != self.renderer_id { continue; }
            match decoded.result {
                Ok((pixels,count,delay)) => {
                    // A picture smaller than requested is the whole source: never ask for more, and file it
                    // under the side the next frame will ask for so it is not decoded again.
                    let mut decoded_key = decoded.key.clone();
                    // Rightmost splits, like `canonical_key`: a source may contain `@` or `#`.
                    let sized = decoded.key.rsplit_once('#').map_or(decoded.key.as_str(), |(head,_frame)| head);
                    if let Some((source,side)) = sized.rsplit_once('@') {
                        let got = pixels.width.max(pixels.height);
                        if side.parse::<u32>().is_ok_and(|side| got < side) {
                            self.native_sides.insert(source.to_owned(),got);
                            decoded_key = canonical_key(&decoded.key,got);
                        }
                    }
                    if decoded.key.contains('#') {
                        note_decoded_frame(&mut self.gifs,&decoded.key,delay,count,Instant::now());
                        self.gif_keys.insert(decoded_key.clone());
                    }
                    let key = decoded_key;
                    self.cache_preview(&key, &pixels);
                    self.upload(key.clone(),pixels);
                    if let Some(picture) = self.textures.get_mut(&key) {
                        picture.delay = delay;
                        picture.frame_count = count;
                    }
                }
                Err(_) => { if self.failures.len() >= 4096 { self.failures.clear(); } self.failures.insert(decoded.key); }
            }
            // Decoders wait on this queue, so leftover work must bring the renderer back.
            if upload_start.elapsed() >= upload_budget { mailbox.wake(); break; }
        }
        let beat = self.follower.beat();
        let mut requests = Vec::new(); let mut playing = HashSet::new(); let mut video_playing = HashSet::new(); let mut video_pixels: f64 = 0.;
        let count = visible.len().max(1) as f64;
        self.lod_pending = false;
        self.arriving = false;
        let mut live_ids = HashSet::new();
        let mut cached_first_frames = None;
        let timing = crate::timing::enabled() && !crate::timing::seen(crate::timing::ALL_VISIBLE);
        let (mut timing_shown, mut timing_waiting) = (0usize, 0usize);
        for (id,image,world,w,h,_) in visible {
            if timing { timing_shown += 1; }
            live_ids.insert(id);
            if image.source_kind == 1 {
                if self.image_keys.remove(&id).is_some() { self.media_revision += 1; }
                continue; // URL fetches are deliberately not enabled.
            }
            let look = look_of(&image.source);
            self.arriving |= image.flags & ARRIVING != 0 && look.is_some() && !crate::reduced_motion();
            if image.flags & ARRIVING != 0 && look.is_none() {
                // No file yet: reading it would only fail. The flag goes with the frame that follows its arrival.
                if self.image_keys.remove(&id).is_some() { self.media_revision += 1; }
                self.arriving |= !crate::reduced_motion();
                continue;
            }
            if image.media == 2 {
                let key = format!("video:{id}");
                let poster = format!("poster:{}",image.source);
                let preview = format!("preview:{poster}");
                let command = self.media.get(&id).cloned();
                let need_seek = command.as_ref().and_then(|c| c.seek).filter(|t| t.is_finite());
                let want_play = image.flags & 4 != 0 && w.min(h) >= 48. && command.as_ref().is_some_and(|c| c.playing)
                    && (video_playing.contains(&key) || video_playing.len() < 6);
                let want_decoder = want_play || (image.flags & 4 != 0 && need_seek.is_some());
                let mut created = false;
                if want_decoder {
                    let ratio = (12_400_000.-video_pixels).clamp(0.,12_400_000./6.)/(w*h).max(1.);
                    let fit = ratio.sqrt().min(1.);
                    let decode_w = (w.max(64.)*fit).min(image.native[0] as f64).max(1.);
                    let decode_h = (h.max(64.)*fit).min(image.native[1] as f64).max(1.);
                    if fit > 0. && !self.videos.contains_key(&id) && !self.failures.contains(&key) {
                        match self.blob(board,&image.source).ok_or(String::new()).and_then(|path| Video::new(&path,decode_w,decode_h)) {
                            Ok(video) => { self.videos.insert(id,video); created = true; }
                            Err(_) => { self.failures.insert(key.clone()); }
                        }
                    }
                    if want_play {
                        video_playing.insert(key.clone());
                        video_pixels += decode_w * decode_h;
                    }
                }
                if let Some(video) = self.videos.get_mut(&id) {
                    if let Some(command) = &command {
                        // Apply looping, audio/speed and any seek before set_playing so starting
                        // uses the chosen speed/position and paused edits never auto-start the player.
                        video.set_looping(command.looping);
                        video.set_audio(command.muted, command.volume, command.speed);
                        if let Some(target) = need_seek {
                            video.seek(target);
                            if let Some(entry) = self.media.get_mut(&id) { entry.seek = None; }
                        } else if created && command.time.is_finite() && command.time > 0.05 {
                            video.seek(command.time);
                        }
                        video.set_playing(command.playing && want_play);
                    }
                    if let Some(pixels) = video.frame() { self.upload(key.clone(),pixels); }
                }
                if self.textures.contains_key(&key) {
                    if self.image_keys.insert(id,key.clone()).as_ref() != Some(&key) { self.media_revision += 1; }
                    self.visible_keys.insert(key.clone());
                } else if self.textures.contains_key(&poster) {
                    if self.image_keys.insert(id,poster.clone()).as_ref() != Some(&poster) { self.media_revision += 1; }
                    self.visible_keys.insert(poster.clone());
                } else if self.textures.contains_key(&preview) {
                    if self.image_keys.insert(id,preview.clone()).as_ref() != Some(&preview) { self.media_revision += 1; }
                } else if self.image_keys.remove(&id).is_some() {
                    self.media_revision += 1;
                }
                if !self.textures.contains_key(&key) && !self.textures.contains_key(&poster) && !self.failures.contains(&poster) {
                    if timing { timing_waiting += 1; }
                    if let Some(path) = self.blob(board,&image.source) {
                        let side = w.max(h).ceil().clamp(1.,2048.) as u32;
                        requests.push(Request { renderer_id:self.renderer_id,binding_gen:board.binding_gen,key:format!("poster:{}",image.source),path,side,frame:0,video:true,cost:decode_cost(image.native,side) });
                    }
                }
                continue;
            }
            let preview = format!("preview:{}", image.source);
            let scale = (world.0[0].hypot(world.0[1])).max(world.0[2].hypot(world.0[3]));
            let crop = image.crop[2].min(image.crop[3]).max(1e-6) as f64;
            let native = image.native[0].max(image.native[1]).max(1).min(self.native_sides.get(&image.source).copied().unwrap_or(u32::MAX));
            let bias = if self.perf_mode == PerfMode::LowZoom && scale < 1. { 0.5 } else { 1. };
            let needed = f64::from(image.size[0].max(image.size[1])) / crop * scale * self.bounds.dpr * bias;
            let aspect = short_side_ratio(image.native);
            let fair = (self.texture_budget as f64*0.9/(count*aspect*(4.*4./3.))).sqrt();
            let (lod_source, lod) = self.image_lods.entry(id).or_default();
            if *lod_source != image.source {
                lod_source.clone_from(&image.source);
                *lod = ImageLod::default();
            }
            let side = if look.is_some() { LOOK_SIDE } else { lod.update(needed, native, fair) };
            let source = format!("{}@{side}",image.source);
            let command = self.media.get(&id).cloned();
            let animate = image.media == 1 && image.flags & 4 != 0 && w.min(h) >= 48.
                && command.as_ref().is_some_and(|command| command.playing) && (playing.contains(&source) || playing.len() < 12);
            let frame = if image.media == 1 && command.is_some() {
                let cmd = command.as_ref().unwrap();
                let gif_source = image.source.clone();
                let seek = cmd.seek.filter(|t| t.is_finite()).map(|t| t.max(0.).round() as usize);
                let start_gif = || {
                    let (count, delay) = seek.and_then(|index| self.textures.get(&format!("{source}#{index}")))
                        .or_else(|| self.textures.get(&format!("{source}#0")))
                        .or_else(|| self.textures.iter()
                            .filter(|(key, picture)| picture.frame_count > 1 && key_source(key) == gif_source)
                            .max_by_key(|(_, picture)| picture.touched)
                            .map(|(_, picture)| picture))
                        .map_or((1, 0.1), |picture| (picture.frame_count, picture.delay));
                    Gif { index: 0, count, delay, due: Instant::now() + Duration::from_secs_f64(delay), source: gif_source.clone() }
                };
                let gif = self.gifs.entry(id).or_insert_with(start_gif);
                // A replaced image on the same item starts at frame zero of its own source.
                if gif.source != gif_source { *gif = start_gif(); }
                if let Some(index) = seek {
                    gif.index = if gif.count > 1 { index % gif.count } else { index };
                    let rate = cmd.speed.clamp(0.25, 4.0);
                    gif.due = Instant::now() + Duration::from_secs_f64((gif.delay / rate).max(0.01));
                    if let Some(entry) = self.media.get_mut(&id) { entry.seek = None; }
                    self.media_revision += 1;
                }
                if animate {
                    playing.insert(source.clone());
                    let rate = cmd.speed.clamp(0.25, 4.0);
                    if gif.count > 1 && crate::beat::is_due(gif.due, beat, Instant::now()) {
                        if !cmd.looping && gif.index + 1 >= gif.count {
                            if let Some(entry) = self.media.get_mut(&id) { entry.playing = false; }
                        } else {
                            let next = (gif.index + 1) % gif.count;
                            let next_key = format!("{source}#{next}");
                            if self.textures.contains_key(&next_key) {
                                gif.index = next;
                                gif.delay = self.textures[&next_key].delay;
                                gif.due = crate::beat::next_due(gif.due, gif.delay, rate, Instant::now(), beat);
                                self.media_revision += 1;
                            }
                        }
                    }
                }
                gif.index
            } else { 0 };
            let key = format!("{source}#{frame}");
            // A blur is a few bytes in the name itself: no file, no decode queue.
            // A few per frame: a board of thousands stays smooth.
            if look.is_some() && looks_left == 0 && !self.textures.contains_key(&key) { self.lod_pending = true; }
            if let Some(text) = look && looks_left > 0 && !self.textures.contains_key(&key) && !self.failures.contains(&key) {
                looks_left -= 1;
                let pixels = ref_pur::look::decode(text)
                    .and_then(|(w, h, rgba)| image::RgbaImage::from_raw(w, h, rgba))
                    .and_then(|rgba| crate::anim::rgba_to_premul_bgra(&rgba, false).ok());
                match pixels {
                    Some(pixels) => self.upload(key.clone(), pixels),
                    None => { self.failures.insert(key.clone()); }
                }
            }
            let current = self.image_keys.get(&id)
                .filter(|key| picture_of(key_source(key)) == picture_of(&image.source) && self.textures.contains_key(*key));
            let keep_existing = self.camera_changed.elapsed() < Duration::from_millis(180)
                && image.media == 0 && current.is_some_and(|key| !key.starts_with("preview:"));
            if keep_existing && !self.textures.contains_key(&key) && !self.failures.contains(&key) { self.lod_pending = true; }
            let selected = if self.textures.contains_key(&key) { Some(key.clone()) }
                else if let Some(current) = current { Some(current.clone()) }
                else {
                    cached_first_frames.get_or_insert_with(|| self.cached_first_frames())
                        .get(picture_of(&image.source)).map(|(_, key)| key).filter(|key| self.textures.contains_key(*key))
                        .cloned().or_else(|| self.textures.contains_key(&preview).then_some(preview))
                };
            if let Some(selected) = selected {
                if self.image_keys.get(&id) != Some(&selected) {
                    if image.media == 0 {
                        if let Some(old) = current { self.previous.insert(id,(old.clone(),Instant::now())); }
                        else { self.previous.remove(&id); }
                    }
                    self.image_keys.insert(id,selected.clone());
                    self.media_revision += 1;
                }
                self.visible_keys.insert(selected.clone());
                if let Some(picture) = self.textures.get_mut(&selected) { picture.touched = Instant::now(); }
            } else if self.image_keys.remove(&id).is_some() { self.media_revision += 1; }
            let needs = !self.textures.contains_key(&key) && !self.failures.contains(&key) && !keep_existing;
            // Final = the texture at the side wanted for this zoom and budget is uploaded (or its decode failed).
            if timing && !self.textures.contains_key(&key) && !self.failures.contains(&key) { timing_waiting += 1; }
            // The next few frames, so a slow one is ready before it is due.
            let ahead: Vec<usize> = self.gifs.get(&id).filter(|gif| animate && gif.count > 0)
                .map_or_else(Vec::new, |gif| (1..=crate::anim::AHEAD.min(gif.count - 1).max(1)).map(|step| (gif.index + step) % gif.count).collect());
            let next_missing = ahead.iter().any(|next| !self.textures.contains_key(&format!("{source}#{next}")));
            for next in &ahead { self.visible_keys.insert(format!("{source}#{next}")); }
            if needs || next_missing {
                if let Some(path) = self.blob(board,&image.source) {
                    if needs { requests.push(Request { renderer_id:self.renderer_id,binding_gen:board.binding_gen,key:key.clone(),path:path.clone(),side,frame,video:false,cost:decode_cost(image.native,side) }); }
                    for next in ahead {
                        let next_key = format!("{source}#{next}");
                        if !self.textures.contains_key(&next_key) && !self.failures.contains(&next_key) && !requests.iter().any(|r| r.key == next_key) {
                            requests.push(Request { renderer_id:self.renderer_id,binding_gen:board.binding_gen,key:next_key,path:path.clone(),side,frame:next,video:false,cost:decode_cost(image.native,side) });
                        }
                    }
                }
            }
        }
        self.gifs.retain(|id,_| live_ids.contains(id));
        self.videos.retain(|id,_| live_ids.contains(id));
        if content_changed {
            self.image_lods.retain(|id, _| scene.nodes.get(id).is_some_and(|entry| matches!(entry.content, Content::Image(_))));
            let old_keys = self.image_keys.len();
            self.image_keys.retain(|id,key| scene.nodes.get(id).is_some_and(|entry| match &entry.content {
                Content::Image(image) => image.source_kind == 0 && if image.media == 2 { key.starts_with("video:") || key_source(key) == format!("poster:{}",image.source) } else { picture_of(key_source(key)) == picture_of(&image.source) },
                _ => false,
            }));
            if old_keys != self.image_keys.len() { self.media_revision += 1; }
        }
        let old_previous = self.previous.len();
        self.previous.retain(|id,(key,time)| {
            let keep = live_ids.contains(id) && time.elapsed() < Duration::from_millis(120);
            if keep { self.visible_keys.insert(key.clone()); }
            keep
        });
        if old_previous != self.previous.len() { self.media_revision += 1; }
        if timing {
            let idle = requests.is_empty() && !self.lod_pending && !self.glyphs.as_ref().is_some_and(|g| g.pending()) && self.pool.as_ref().unwrap().pending() == 0;
            self.timing.0 = timing_shown;
            self.timing.1 = board.board.is_some() && timing_shown > 0 && timing_waiting == 0 && idle;
        }
        self.pool.as_ref().unwrap().schedule(board.binding_gen, requests);
        self.drop_stale_text_rasters(None);
        self.trim_textures(None, 0);
        let mut progress = Vec::new();
        for (&id, command) in &mut self.media {
            let (mut time, mut duration, mut is_playing) = self.videos.get_mut(&id).map_or((command.time, 0., command.playing), |video| {
                let p = video.progress();
                if command.playing && !p.playing {
                    video.set_playing(false);
                }
                (p.time, p.duration, p.playing)
            });
            if let Some(gif) = self.gifs.get(&id) { time = gif.index as f64; duration = gif.count as f64; is_playing = command.playing; }
            if command.playing && !is_playing {
                command.playing = false;
            }
            let state = self.media_last.entry(id).or_insert((!is_playing, f64::NAN, f64::NAN, Instant::now() - Duration::from_secs(1)));
            let stepped = !is_playing && ((state.1 - time).abs() > 1e-4 || !state.1.is_finite());
            let duration_changed = (state.2 - duration).abs() > 1e-4 || !state.2.is_finite();
            if state.0 != is_playing || stepped || duration_changed || state.3.elapsed() >= Duration::from_millis(250) {
                progress.push(MediaProgress { id:id.to_string(), playing:is_playing, time, duration, binding_gen: board.binding_gen });
                *state = (is_playing, time, duration, Instant::now());
            }
        }
        let changed = before != self.media_revision || std::mem::take(&mut self.video_frame);
        if timing && self.timing.1 && !changed && self.timing.2 == self.media_revision { self.mark_all_visible(); }
        (changed, progress)
    }
    #[cold]
    fn mark_all_visible(&self) {
        let (glyphs, pages) = self.glyphs.as_ref().map_or((0, 0), |g| { let s = g.stats(); (s.glyphs, s.pages) });
        eprintln!("MIREF_TIMING_INFO visible_images={} textures={} gpu_mib={:.0} glyphs={} glyph_pages={}", self.timing.0,
            self.textures.len().saturating_sub(1), self.textures.values().map(|p| p.bytes).sum::<u64>() as f64/1048576., glyphs, pages);
        crate::timing::mark(crate::timing::ALL_VISIBLE);
    }
    fn blob(&mut self, board: &Board, source: &str) -> Option<std::path::PathBuf> {
        let id = source.split('~').next()?;
        if let Some(path) = self.blob_paths.get(id).filter(|path| path.is_file()) { return Some(path.clone()); }
        if let Some(path) = assets::find_blob(&board.root, board.board.as_deref(), board.active.as_deref(), id) {
            self.blob_paths.insert(id.to_owned(), path.clone());
            return Some(path);
        }
        assets::linked_blob(board, id)
    }
    fn base_shape(t: Transform, alpha: f32, tint: u32, _origin: [f64;2]) -> Shape {
        let [a,b,c,d,x,y] = t.0;
        let hi_x = x as f32; let hi_y = y as f32;
        Shape { row0:[a as f32,c as f32,hi_x,(x-hi_x as f64) as f32],row1:[b as f32,d as f32,hi_y,(y-hi_y as f64) as f32],
            fill:color(u32::MAX,alpha,tint),uv:[0.,0.,1.,1.],..Shape::zeroed() }
    }
    fn rectangle(shape: &mut Shape, rect: [f32;4]) { shape.rect = [rect[0]+rect[2]*0.5,rect[1]+rect[3]*0.5,rect[2].abs()*0.5,rect[3].abs()*0.5]; }
    fn image_geometry(mut shape: Shape, image: &Image, loaded: bool) -> (Shape, Option<Vec<PathVertex>>) {
        Self::rectangle(&mut shape, [0., 0., image.size[0], image.size[1]]);
        shape.params[0] = image.radius;
        let mesh = image.lasso.as_ref().map(|points| {
            let subpath = Subpath {
                closed: true,
                points: points.iter().map(|p| [p[0] * image.size[0], p[1] * image.size[1]]).collect(),
            };
            tessellate(&[subpath], false, u32::MAX, 0, 0.0, true)
                .pop().map(|(vertices, _, _)| vertices).unwrap_or_default()
        });
        let ellipse = image.flags & 0x10 != 0;
        shape.params[1] = match (loaded, mesh.is_some(), ellipse) {
            (true, true, _) => 5.,
            (true, false, _) => 2.,
            (false, true, _) => 4., // Solid path without an image fade.
            (false, false, true) => 1.,
            (false, false, false) => 0.,
        };
        shape.params[3] = f32::from(image.flags & 2 != 0);
        shape.uv = image.crop;
        shape.grid[3] = f32::from(ellipse);
        if let Some([exposure, contrast, highlights, shadows, saturation, temperature, tint, sepia,
            sharpness, black, mid, white]) = image.adjust
        {
            shape.timing[1] = 1.;
            shape.adjust0 = [exposure, contrast, highlights, shadows];
            shape.adjust1 = [saturation, temperature, tint, sepia];
            shape.adjust2 = [sharpness, black, mid, white];
            shape.grid[0] = f32::from(use_p3());
            shape.grid[1] = f32::from(image.flags & 1 != 0);
        }
        (shape, mesh)
    }
    fn build_graphics(build: &mut Build, base: Shape, draws: &[Draw], alpha: f32, tint: u32) {
        for draw in draws {
            let mut shape = base;
            shape.fill = color(draw.fill, alpha, tint);
            shape.stroke = color(draw.stroke, alpha, tint);
            shape.params[2] = draw.stroke_width;
            match &draw.geometry {
                Geometry::Rect(rect) => Self::rectangle(&mut shape, *rect),
                Geometry::RoundRect(rect, radius) => {
                    Self::rectangle(&mut shape, *rect);
                    shape.params[0] = *radius;
                }
                Geometry::Ellipse(rect) => {
                    shape.rect = [rect[0], rect[1], rect[2].abs(), rect[3].abs()];
                    shape.params[1] = 1.;
                }
                Geometry::Path { holes, paths } => {
                    // Use hardware 4x MSAA for filled paths instead of displaced feather skirts:
                    // averaged boundary normals fold small triangles at tight curves and corners,
                    // while zero-area sliver normals lose AA entirely. Strokes keep feathering for
                    // subpixel thinning coverage.
                    let msaa_fill = draw.fill & 255 != 0;
                    let tess = {
                        let _span = crate::timing::frame::span("c.tessellate");
                        tessellate(paths, *holes, draw.fill, draw.stroke, draw.stroke_width, !msaa_fill)
                    };
                    for (points, ink, is_stroke) in tess {
                        if points.is_empty() { continue; }
                        let mut path_shape = shape;
                        if !is_stroke && msaa_fill {
                            build.multisampled = true;
                        }
                        path_shape.params[1] = 4.;
                        path_shape.params[2] = if is_stroke { draw.stroke_width } else { 0. };
                        path_shape.fill = color(ink, alpha, tint);
                        build.add(path_shape, String::new(), false, Some(&points));
                    }
                    continue;
                }
                Geometry::WindingPath(paths) => {
                    // Sample the union mesh directly. Moving its boundary vertices to
                    // make an AA fringe can fold small triangles back over their neighbors.
                    let _span = crate::timing::frame::span("c.tessellate");
                    for (points, _, _) in tessellate(paths, false, draw.fill, 0, 0., false) {
                        if points.is_empty() { continue; }
                        build.multisampled = true;
                        shape.params[1] = 4.;
                        shape.params[2] = 0.;
                        build.add(shape, String::new(), false, Some(&points));
                    }
                    continue;
                }
            }
            build.add(shape, String::new(), false, None);
        }
    }
    fn rebuild(&mut self, scene: &Scene) {
        self.sync_raster_fonts();
        let revision = scene.content_revision;
        let glyph_epoch = self.glyphs.as_ref().map(|g| g.epoch());
        let settling = (self.surface.is_some() || self.glyphs.as_ref().is_some_and(|g| !g.synchronous()))
            && self.camera_changed.elapsed() < Duration::from_millis(180);
        let dpr = self.bounds.dpr;
        let rebuild = rebuild_needed(
            self.text_mode,
            glyph_epoch,
            self.cached_glyph_epoch,
            revision,
            self.cached_revision,
            scene.structure_revision,
            self.cached_structure,
            self.media_revision,
            self.cached_media,
        );
        let strike_changed = self.text_mode == TextMode::Field && !settling
            && glyph_epoch == Some(self.cached_glyph_epoch)
            && self.glyphs.as_mut().is_some_and(|glyphs| glyphs.retarget_needed(|id| {
                scene.world(id).filter(|(_, alpha, _)| *alpha > 0.)
                    .map(|(world, _, _)| text_scale(world, dpr).max(1e-5) as f32)
            }));
        if !rebuild && !strike_changed { return; }
        let _span = crate::timing::frame::span("c.rebuild");
        self.rebuilds = self.rebuilds.wrapping_add(1);
        let mut builds: Vec<Build> = Vec::new();
        self.has_text = false;
        self.text_live.clear();
        // While the camera moves, a run with an older raster keeps it; at rest rasters fit a time budget.
        // Exports (no surface) always raster everything.
        // A run with no raster yet rasters within the budget even while moving; past it, a later frame draws it.
        let budget_end = Instant::now() + TEXT_RASTER_BUDGET;
        let text_deadline = if settling { Instant::now() } else { budget_end };
        let mut text_last = HashMap::new();
        let mut seen_text = HashSet::new();
        if self.text_mode == TextMode::Field {
            if let Some(glyphs) = &mut self.glyphs {
                if self.cached_glyph_epoch != u64::MAX && glyphs.epoch() != self.cached_glyph_epoch {
                    self.textures.retain(|k, _| !k.starts_with("glyphs:"));
                    #[cfg(target_os = "macos")]
                    self.glyph_sampled.clear();
                }
            }
            prepare_glyphs_for_rebuild(&mut self.glyphs, scene, &mut seen_text);
        }
        let mut transforms: HashMap<u32,(usize,Transform,f32,u32,bool)> = HashMap::new();
        for &id in scene.draw_order() {
            let entry = &scene.nodes[&id]; let n = &entry.node;
            let (batch,t,alpha,tint,visible) = if n.parent == 0 {
                let index = builds.len();
                builds.push(Build { root: id, ..Default::default() });
                (index,Transform::IDENTITY,n.alpha,n.tint,n.visible)
            } else {
                let Some(&(batch,parent,alpha,tint,visible)) = transforms.get(&n.parent) else { continue; };
                if scene.camera == Some(id) {
                    let index = builds.len();
                    builds.push(Build { root: id, ..Default::default() });
                    (index,Transform::IDENTITY,alpha*n.alpha,multiply_tint(tint,n.tint),visible && n.visible)
                } else { (batch,parent.then(n.transform),alpha*n.alpha,multiply_tint(tint,n.tint),visible && n.visible) }
            };
            transforms.insert(id,(batch,t,alpha,tint,visible));
            if !visible || alpha == 0. { continue; }
            if matches!(entry.content,Content::Empty) { continue; }
            // A camera subtree may sit between two overlays belonging to its
            // ancestor. Split the ancestor batch on return to preserve painter order.
            let root = builds[batch].root;
            let batch = if builds.last().is_some_and(|build| build.root == root) { builds.len()-1 } else {
                builds.push(Build { root, ..Default::default() }); builds.len()-1
            };
            let build = &mut builds[batch];
            if build.shapes.is_empty() { build.origin = [t.0[4],t.0[5]]; }
            let base = Self::base_shape(t,alpha,tint,build.origin);
            match &entry.content {
                Content::Graphics(draws) => Self::build_graphics(build, base, draws, alpha, tint),
                Content::Image(image) => {
                    let current = self.image_keys.get(&id).filter(|key| self.textures.contains_key(*key));
                    let (mut shape, lasso_vertices) = Self::image_geometry(base, image, current.is_some());
                    let mesh = lasso_vertices.as_deref();
                    let placeholder_rgb = if scene.header.as_ref().is_some_and(|h| h.flags & 2 != 0) { 0x343941ff } else { 0xe0e3e8ff };
                    let placeholder = color(placeholder_rgb, alpha, tint);
                    if let Some(key) = current {
                        let nearest = image.flags & 1 != 0;
                        let previous = self.previous.get(&id).filter(|(old,_)| self.textures.contains_key(old));
                        if let Some((old, _)) = previous {
                            let mut previous = shape;
                            previous.timing[0] = -1.;
                            previous.stroke = placeholder;
                            build.add(previous, old.clone(), nearest, mesh);
                        }
                        shape.stroke = if previous.is_some() { [0.;4] } else { placeholder };
                        shape.timing[0] = if image.media == 0 { self.textures[key].born } else { -1. };
                        shape.timing[3] = f32::from(key.starts_with("video:") && use_p3());
                        build.add(shape, key.clone(), nearest, mesh);
                        if image.flags & ARRIVING != 0 && !crate::reduced_motion() {
                            // Only light: the blur below stays what it is.
                            let mut light = shape;
                            light.fill = color(placeholder_rgb, alpha * 0.25, tint);
                            light.stroke = [0.;4];
                            light.timing = [0., 2., 0., 0.];
                            build.add(light, String::new(), false, mesh);
                        }
                    } else {
                        shape.fill = placeholder;
                        // Without a picture `timing.y` says whether light runs over the stand-in (canvas.wgsl).
                        shape.timing[1] = if image.flags & ARRIVING != 0 && !crate::reduced_motion() { 2. } else { 0. };
                        build.add(shape, String::new(), false, mesh);
                    }
                }
                Content::Text(runs) => {
                    self.has_text = true;
                    let world = scene.world(id).map(|w| w.0).unwrap_or(t);
                    let scale = text_scale(world, dpr).max(1e-5);
                    if self.text_mode == TextMode::Field {
                        seen_text.insert(id);
                        let glyphs = self.glyphs.get_or_insert_with(|| Glyphs::new(None));
                        for run in glyphs.node(id, entry.revision, runs, scale as f32, settling) {
                            let mut shape = base;
                            shape.rect = [run.origin[0], run.origin[1], 0., 0.];
                            shape.params[1] = SDF_GLYPH_TAG; shape.fill = color(run.color, alpha, tint);
                            shape.timing[2] = f32::from(display_values());
                            build.add_glyphs(shape, &run.spans);
                        }
                    } else {
                    let clip = WorldBounds::rect(0.,0.,self.bounds.width,self.bounds.height).transformed(world.inverse().unwrap_or(Transform::IDENTITY));
                    // Rastering a screen beyond the view keeps a long line valid through a normal pan.
                    let cell = (clip.max[0]-clip.min[0]).max(clip.max[1]-clip.min[1]).max(1e-6);
                    let snap = [(clip.min[0]/cell).floor()*cell-cell,(clip.min[1]/cell).floor()*cell-cell,(clip.max[0]/cell).ceil()*cell+cell,(clip.max[1]/cell).ceil()*cell+cell];
                    let mut clips = vec![snap];
                    if self.surface.is_none() {
                        clips.clear();
                        // Tile in integral raster pixels so long export lines do not hit the text bitmap cap.
                        let left = (clip.min[0] * scale).floor() as i64;
                        let top = (clip.min[1] * scale).floor() as i64;
                        let right = (clip.max[0] * scale).ceil() as i64;
                        let bottom = (clip.max[1] * scale).ceil() as i64;
                        for y in (top..bottom).step_by(2048) {
                            for x in (left..right).step_by(2048) {
                                clips.push([x as f64 / scale, y as f64 / scale,
                                    (x + 2048).min(right) as f64 / scale,
                                    (y + 2048).min(bottom) as f64 / scale]);
                            }
                        }
                    }
                    for snap in clips {
                        for (index,run) in runs.iter().enumerate() {
                            let rgb = text_rgb(run.color, tint);
                            let [r, g, b] = rgb;
                            let run_key = format!("text:{id}:{}:{index}:",entry.revision);
                            let whole = format!("{run_key}{scale:.6}");
                            let mixed = format!("{run_key}rgba{r:02x}{g:02x}{b:02x}:{scale:.6}");
                            let tile = |key| format!("{key}:{:.1}:{:.1}:{:.1}:{:.1}",snap[0],snap[1],snap[2],snap[3]);
                            let part = tile(&whole);
                            let mixed_part = tile(&mixed);
                            let found = [&whole,&mixed].into_iter().filter(|_| self.surface.is_some())
                                .chain([&part,&mixed_part])
                                .find(|key| self.textures.contains_key(*key)).cloned();
                            let local = [snap[0]-run.x as f64, snap[1]-run.baseline as f64,
                                snap[2]-run.x as f64, snap[3]-run.baseline as f64];
                            let stale = self.text_last.get(&run_key).filter(|key| self.surface.is_some()
                                && self.textures.contains_key(*key)
                                && self.text_rects.get(*key).is_some_and(|meta| meta.rgb.is_none_or(|baked| baked == rgb))).cloned();
                            let now = Instant::now();
                            let pick = pick_text(found,stale,now >= text_deadline,self.surface.is_some() && now >= budget_end);
                            let ready = match pick {
                                TextPick::Exact(key) => self.text_rects.get(&key).copied().map(|meta| (key,meta)),
                                TextPick::Older(key) => { self.text_more = true; self.text_rects.get(&key).copied().map(|meta| (key,meta)) }
                                TextPick::Later => { self.text_more = true; self.text_owed = true; None }
                                TextPick::Raster => {
                                    let _span = crate::timing::frame::span("c.text_raster");
                                    if rust_text() || !cfg!(target_os = "macos") {
                                        colour_raster(run,scale,local,rgb)
                                    } else {
                                        raster::raster_text(run,scale,local).ok().map(|pixels| (pixels, false))
                                    }
                                }.map(|(raster,coloured)| {
                                    let TextPixels { pixels,rect,complete } = raster;
                                    let complete = complete && self.surface.is_some();
                                    let key = match (coloured, complete) {
                                        (true, true) => mixed,
                                        (true, false) => mixed_part,
                                        (false, true) => whole,
                                        (false, false) => part,
                                    };
                                    let meta = TextTexture { rect, rgb: coloured.then_some(rgb), whole: complete };
                                    self.upload(key.clone(),pixels);
                                    if let Some(picture) = self.textures.get_mut(&key) { picture.born = -1.; }
                                    self.text_rects.insert(key.clone(),meta); (key,meta)
                                }),
                            };
                            if let Some((key,meta)) = ready {
                                if self.surface.is_some() {
                                    text_last.insert(run_key,key.clone());
                                }
                                let mut shape = base;
                                let rect = meta.rect;
                                Self::rectangle(&mut shape,[run.x+rect[0],run.baseline+rect[1],rect[2],rect[3]]);
                                shape.params[1] = 2.; shape.fill = color(run.color,alpha,tint);
                                if meta.rgb.is_some() {
                                    shape.fill = [shape.fill[3]; 4];
                                    shape.timing[3] = f32::from(use_p3());
                                }
                                shape.timing[0] = -1.; shape.timing[2] = f32::from(display_values());
                                self.visible_keys.insert(key.clone()); self.text_live.insert(key.clone());
                                build.add(shape,key,false,None);
                            }
                        }
                    }
                    }
                }
                Content::Grid(grid) => {
                    let mut shape = base; Self::rectangle(&mut shape,[0.,0.,grid.size[0],grid.size[1]]);
                    shape.params[1] = 3.; shape.grid = [grid.spacing,grid.offset[0],grid.offset[1],grid.style as f32];
                    shape.fill = color(if scene.header.as_ref().is_some_and(|h| h.flags & 2 != 0) { u32::MAX } else { 0x202936ff },alpha,tint);
                    build.add(shape,String::new(),false,None);
                }
                Content::Particles(particles) => for particle in particles {
                    let mut shape = base; Self::rectangle(&mut shape,particle.rect); shape.fill = color(particle.color,alpha,tint);
                    build.add(shape,String::new(),false,None);
                },
                Content::Empty => {}
            }
        }
        if self.surface.is_some() { self.text_last = text_last; }
        if self.text_mode == TextMode::Field {
            if let Some(glyphs) = &mut self.glyphs {
                glyphs.end_rebuild(&seen_text);
                self.cached_glyph_epoch = glyphs.epoch();
            }
            if self.has_text && self.surface.is_some() && self.camera_changed.elapsed() < Duration::from_millis(180) {
                self.text_pending = true;
            }
        }
        let _buffers = crate::timing::frame::span("c.buffers");
        self.batches = builds.into_iter().filter_map(|build| {
            let root = build.root;
            let leaf_revision = scene.is_leaf_chrome(root)
                .then(|| scene.nodes.get(&root).map(|e| e.revision))
                .flatten();
            let gpu = self.upload_build(build);
            if gpu.is_none() && leaf_revision.is_none() { return None; }
            Some(Batch { root, leaf_revision, gpu })
        }).collect();
        self.cached_revision = revision; self.cached_structure = scene.structure_revision; self.cached_media = self.media_revision;
    }
    fn upload_build(&self, build: Build) -> Option<GpuBatch> {
        if build.vertices.is_empty() { return None; }
        let shapes = shared_buffer(&self.device,"canvas retained shapes",bytemuck::cast_slice(&build.shapes),wgpu::BufferUsages::STORAGE);
        let vertices = shared_buffer(&self.device,"canvas retained vertices",bytemuck::cast_slice(&build.vertices),wgpu::BufferUsages::VERTEX);
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label:Some("canvas batch"),layout:&self.scene_layout,entries:&[
            wgpu::BindGroupEntry { binding:1,resource:shapes.as_entire_binding() },
        ] });
        Some(GpuBatch { bind, _shapes: shapes, vertices, calls: build.calls, multisampled: build.multisampled })
    }
    fn build_leaf_batch(&self, scene: &Scene, id: u32) -> Option<GpuBatch> {
        let entry = scene.nodes.get(&id)?;
        let n = &entry.node;
        if !n.visible || n.alpha == 0. { return None; }
        let mut build = Build { root: id, ..Default::default() };
        let base = Self::base_shape(Transform::IDENTITY, n.alpha, n.tint, build.origin);
        match &entry.content {
            Content::Graphics(draws) => Self::build_graphics(&mut build, base, draws, n.alpha, n.tint),
            Content::Grid(grid) => {
                let mut shape = base;
                Self::rectangle(&mut shape, [0., 0., grid.size[0], grid.size[1]]);
                shape.params[1] = 3.;
                shape.grid = [grid.spacing, grid.offset[0], grid.offset[1], grid.style as f32];
                shape.fill = color(
                    if scene.header.as_ref().is_some_and(|h| h.flags & 2 != 0) { u32::MAX } else { 0x202936ff },
                    n.alpha,
                    n.tint,
                );
                build.add(shape, String::new(), false, None);
            }
            _ => return None,
        }
        self.upload_build(build)
    }
    fn refresh_leaf_batches(&mut self, scene: &Scene) {
        for i in 0..self.batches.len() {
            let Some(cached) = self.batches[i].leaf_revision else { continue; };
            let root = self.batches[i].root;
            let Some(entry) = scene.nodes.get(&root) else { continue; };
            if entry.revision == cached { continue; }
            self.batches[i].gpu = self.build_leaf_batch(scene, root);
            self.batches[i].leaf_revision = Some(entry.revision);
        }
    }
    fn encode(&mut self, scene: &Scene, view: &wgpu::TextureView) -> wgpu::CommandBuffer {
        self.rebuild(scene);
        self.refresh_leaf_batches(scene);
        if !self.upload_glyphs() {
            self.rebuild(scene);
            self.refresh_leaf_batches(scene);
        }
        let multisampled = self.batches.iter().any(|batch| {
            batch.gpu.as_ref().is_some_and(|gpu| gpu.multisampled) && scene.world(batch.root).is_some()
        });
        let target = view.texture();
        if !multisampled {
            self.multisample_target = None;
        } else if self.multisample_target.as_ref().is_none_or(|msaa| {
            msaa.texture().size() != target.size() || msaa.texture().format() != target.format()
        }) {
            self.multisample_target = Some(self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("canvas winding fill AA"),
                size: target.size(),
                mip_level_count: 1,
                sample_count: PATH_MSAA_SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format: target.format(),
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TRANSIENT_ATTACHMENT,
                view_formats: &[],
            }).create_view(&Default::default()));
        }
        let header = scene.header.as_ref();
        let flags = header.map_or(0,|h| h.flags);
        let filter_mode = match (flags >> 3) & 7 {
            0 if flags & 1 != 0 => 1u32,
            mode => mode,
        };
        let filter_param = match filter_mode {
            2 => ((flags >> 8) & 0xff) as f32 / 100.,
            3 => ((flags >> 8) & 0xff) as f32 / 255.,
            _ => 0.,
        };
        let (mut clear, layer_opaque) = backdrop(header, &mut self.backdrop);
        #[cfg(not(target_os = "macos"))]
        let _ = layer_opaque;
        if filter_mode == 1 { let gray = clear[0]*0.22897+clear[1]*0.69174+clear[2]*0.07929; clear = [gray,gray,gray,clear[3]]; }
        let at_rest = f32::from(self.surface.is_none() || self.camera_changed.elapsed() >= Duration::from_millis(180));
        let cameras:Vec<Camera> = self.batches.iter().map(|batch| {
            let t = scene.world(batch.root).map_or(Transform::IDENTITY,|world| world.0);
            let center = [self.bounds.width*0.5,self.bounds.height*0.5];
            let origin = t.inverse().map_or([0.,0.],|inverse| inverse.point(center[0],center[1]));
            let hi = [origin[0] as f32,origin[1] as f32];
            Camera { row0:[t.0[0] as f32,t.0[2] as f32,center[0] as f32,0.],row1:[t.0[1] as f32,t.0[3] as f32,center[1] as f32,0.],
                viewport:[self.bounds.width as f32,self.bounds.height as f32,self.bounds.dpr as f32,at_rest],
                state:[self.start.elapsed().as_secs_f32(),filter_mode as f32,f32::from(flags & 2 != 0),filter_param],
                origin:[hi[0],hi[1],(origin[0]-hi[0] as f64) as f32,(origin[1]-hi[1] as f64) as f32] }
        }).collect();
        #[cfg(target_os = "macos")]
        if let Some(layer) = &self.layer { layer.setOpaque(layer_opaque); }
        #[cfg(target_os = "macos")]
        let mut sampled_glyphs = HashSet::new();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let msaa = self.multisample_target.as_ref();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor { label:Some("MiRef canvas"),color_attachments:&[Some(wgpu::RenderPassColorAttachment {
                view:msaa.unwrap_or(view),depth_slice:None,resolve_target:msaa.map(|_| view),ops:wgpu::Operations { load:wgpu::LoadOp::Clear(wgpu::Color { r:clear[0] as f64,g:clear[1] as f64,b:clear[2] as f64,a:clear[3] as f64 }),store:if multisampled { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store } } })],..Default::default() });
            pass.set_pipeline(if multisampled { &self.multisample_pipeline } else { &self.pipeline });
            for (batch,camera) in self.batches.iter().zip(&cameras) {
                let Some(gpu_batch) = &batch.gpu else { continue; };
                if scene.world(batch.root).is_none() { continue; }
                pass.set_immediates(0,bytemuck::bytes_of(camera));
                pass.set_bind_group(0,&gpu_batch.bind,&[]); pass.set_vertex_buffer(0,gpu_batch.vertices.slice(..));
                for call in &gpu_batch.calls {
                    let Some(picture) = self.textures.get(&call.texture) else { continue; };
                    #[cfg(target_os = "macos")]
                    if call.texture.starts_with("glyphs:") {
                        sampled_glyphs.insert(&call.texture);
                    }
                    pass.set_bind_group(1,if call.nearest { &picture.nearest } else { &picture.linear },&[]);
                    pass.draw(call.range.clone(),0..1);
                }
            }
        }
        #[cfg(target_os = "macos")]
        self.glyph_sampled.extend(sampled_glyphs.into_iter().cloned());
        encoder.finish()
    }
    /// Uses the same draw pipeline as the canvas, with all media ready and fades disabled.
    pub(crate) fn export(&mut self, scene: &Scene, board: &Board) -> Result<RenderedImage, String> {
        let header = scene.header.as_ref().ok_or("Export frame has no header")?;
        let limit = self.device.limits().max_texture_dimension_2d.min(16384);
        let dimension = |v: f32| (v as f64 * header.dpr as f64).round().clamp(1., limit as f64) as u32;
        let (width, height) = (dimension(header.width), dimension(header.height));
        self.set_bounds(Bounds { width: width as f64, height: height as f64, dpr: 1. });
        let viewport = WorldBounds::rect(0., 0., width as f64, height as f64);
        for &id in scene.draw_order() {
            let entry = &scene.nodes[&id];
            let Content::Image(image) = &entry.content else { continue; };
            let Some((world, alpha, _)) = scene.world(id) else { continue; };
            if alpha <= 0. { continue; }
            let bounds = WorldBounds::rect(0., 0., image.size[0] as f64, image.size[1] as f64);
            if !bounds.transformed(world).intersects(viewport) { continue; }
            let path = self.blob(board, &image.source)
                .ok_or_else(|| format!("Export image is unavailable: {}", image.source))?;
            let scale = world.0[0].hypot(world.0[1]).max(world.0[2].hypot(world.0[3]));
            let crop = image.crop[2].min(image.crop[3]).max(1e-6) as f64;
            let side = (image.size[0].max(image.size[1]) as f64 * scale / crop)
                .ceil().clamp(1., limit as f64) as u32;
            let key = format!("export:{}:{side}:{}", image.source, image.media);
            if !self.textures.contains_key(&key) {
                // Synchronous decoding on this thread guarantees no placeholder enters the export.
                let pixels = if image.media == 2 { video::poster(&path, side)? }
                    else { raster::decode_image(&path, side, 0)?.0 };
                self.upload(key.clone(), pixels);
                if let Some(picture) = self.textures.get_mut(&key) { picture.born = -1.; }
            }
            self.image_keys.insert(id, key);
        }
        self.read_pixels(scene, width, height)
    }
    fn read_pixels(&mut self, scene: &Scene, width: u32, height: u32)
        -> Result<RenderedImage, String> {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas export"), size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[],
        });
        let commands = self.encode(scene, &texture.create_view(&Default::default()));
        self.queue.submit([commands]);
        let stride = (width * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("canvas export readback"), size: stride as u64 * height as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo {
            buffer: &readback, layout: wgpu::TexelCopyBufferLayout {
                offset: 0, bytes_per_row: Some(stride), rows_per_image: Some(height),
            },
        }, texture.size());
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        readback.slice(..).map_async(wgpu::MapMode::Read, move |result| { let _ = tx.send(result); });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mapped = readback.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        let convert_p3 = use_p3();
        for row in mapped.chunks_exact(stride as usize) {
            for pixel in row[..width as usize * 4].chunks_exact(4) {
                let a = pixel[3] as u32;
                let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
                let rgb = [un(pixel[2]), un(pixel[1]), un(pixel[0])];
                let rgb = if convert_p3 { p3_to_srgb(rgb) } else { rgb };
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], pixel[3]]);
            }
        }
        drop(mapped);
        readback.unmap();
        Ok(RenderedImage { width, height, rgba })
    }
    pub(crate) fn draw(&mut self, scene: &Scene) -> bool {
        self.drawn_at = Instant::now();
        if self.bounds.width <= 0. || self.bounds.height <= 0. { return false; }
        let Some(surface) = &self.surface else { return false; };
        let acquire = crate::timing::frame::span("c.acquire");
        let texture = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture) | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                eprintln!("ref-canvas: surface outdated/lost; reconfiguring {}x{}", self.config.width, self.config.height);
                surface.configure(&self.device,&self.config);
                #[cfg(target_os = "macos")]
                apply_macos_layer_colorspace(self.layer.as_deref(), self.screen_color_profile, use_p3());
                return true;
            }
            wgpu::CurrentSurfaceTexture::Timeout => return true,
            _ => return false,
        };
        if let Some(waited) = acquire.elapsed() { self.acquire_wait = waited; }
        drop(acquire);
        let view = texture.texture.create_view(&Default::default());
        let commands = { let _span = crate::timing::frame::span("c.encode"); self.encode(scene,&view) };
        { let _span = crate::timing::frame::span("c.submit"); self.queue.submit([commands]); self.queue.present(texture); }
        crate::timing::frame::interval("c.present_gap", &PRESENT_GAP);
        if crate::timing::enabled() {
            self.timing.2 = self.media_revision;
            if self.timing.0 > 0 { crate::timing::mark(crate::timing::FIRST_FRAME); }
            if self.timing.1 { self.mark_all_visible(); }
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        if !self.logged_first_frame {
            self.logged_first_frame = true;
            let stats = self.stats();
            eprintln!(
                "ref-canvas: first frame presented ({}x{}, nodes={}, textures={}, gpu_bytes={})",
                self.config.width, self.config.height, scene.nodes.len(), stats.textures, stats.gpu_bytes
            );
        }
        false
    }
    /// A fade is running, so every display frame differs.
    pub(crate) fn animating(&self) -> bool {
        (self.arriving && self.drawn_at.elapsed() >= ARRIVING_FRAME) || self.previous.values().any(|(_,born)| born.elapsed() < Duration::from_millis(120)) ||
            self.visible_keys.iter().filter_map(|key| self.textures.get(key)).any(|p| self.start.elapsed().as_secs_f32()-p.born < 0.12)
    }
    /// How long the render loop may sleep while it is active: until the next animation frame is due, at most a tick.
    pub(crate) fn nap(&self) -> Duration {
        let tick = Duration::from_millis(if self.animating() { 8 } else { 16 });
        let now = Instant::now();
        // A frame already due waits for its decode, which wakes the loop itself.
        let beat = self.follower.beat();
        self.gifs.values().filter(|gif| gif.count > 1 && !crate::beat::is_due(gif.due, beat, now))
            .map(|gif| crate::beat::sleep_until(gif.due, beat, now)).min()
            .map_or(tick, |due| due.min(tick).max(Duration::from_micros(200)))
    }
    /// Follow the window's display while a GIF plays here; `awake`: the render loop runs.
    pub(crate) fn follow_display(&mut self, awake: bool, display: u32) {
        self.follower.follow(awake && self.plays_gif(), display);
    }
    pub(crate) fn plays_gif(&self) -> bool { self.gifs.values().any(|gif| gif.count > 1) }
    /// Work is pending that may produce a frame later.
    pub(crate) fn busy(&self) -> bool {
        self.arriving || self.text_pending || self.text_more || self.lod_pending || self.glyphs.as_ref().is_some_and(|g| g.pending()) || self.gifs.values().any(|gif| gif.count > 1) || !self.videos.is_empty() || self.pool.as_ref().is_some_and(|p| p.pending() > 0)
    }
    pub(crate) fn stats(&self) -> Stats {
        let atlas = self.glyphs.as_ref().map_or_else(Default::default, Glyphs::stats);
        Stats {
            gpu_bytes: self.textures.values().map(|p| p.bytes).sum::<u64>() + self.parked_bytes(),
            textures: self.textures.len().saturating_sub(1)
                + self.parked_boards.iter().map(|(_, board)| board.textures.len()).sum::<usize>(),
            decode_queue: self.pool.as_ref().map_or(0, |p| p.pending()),
            glyph_pages: atlas.pages,
            bitmap_glyph_pages: atlas.bitmap_pages,
            glyphs: atlas.glyphs,
            ..Default::default()
        }
    }
    /// Drops every cached image and video texture plus its decode records; visible images, GIFs and
    /// videos load again on the next frame. Media commands, the binding and glyph pages stay, so a
    /// purge does not silently stop playback or re-request the board's assets.
    pub(crate) fn purge_images(&mut self) {
        self.parked_boards.clear();
        self.clear_canvas_state(false);
        if let (Some(pool), Some(board_key)) = (&self.pool, &self.board_key) {
            // Same generation: cancel queued decodes only; an in-flight decode keeps its `active`
            // slot and its pixels are discarded, so the key is never decoded twice at once.
            pool.rebind(board_key.2);
        }
    }
    /// Reads back a single uploaded GPU texture 1:1 into straight-alpha RGBA8 PNG bytes.
    fn readback_texture_png(&self, key: &str) -> Result<Vec<u8>, String> {
        let picture = self.textures.get(key).ok_or_else(|| "Texture is not loaded".to_string())?;
        let width = picture._texture.width().max(1);
        let height = picture._texture.height().max(1);
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas frame readback"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&Default::default());
        let mut shape = Shape::zeroed();
        shape.row0 = [1., 0., 0., 0.];
        shape.row1 = [0., 1., 0., 0.];
        shape.rect = [width as f32 * 0.5, height as f32 * 0.5, width as f32 * 0.5, height as f32 * 0.5];
        shape.fill = [1., 1., 1., 1.];
        shape.params = [0., 2., 0., 0.];
        shape.uv = [0., 0., 1., 1.];
        shape.timing = [-1., 0., 0., 0.];
        let mut build = Build::default();
        build.add(shape, key.to_owned(), true, None);
        let gpu_batch = self.upload_build(build).ok_or_else(|| "Empty frame readback quad".to_string())?;
        let camera = Camera {
            row0: [1., 0., width as f32 * 0.5, 0.],
            row1: [0., 1., height as f32 * 0.5, 0.],
            viewport: [width as f32, height as f32, 1., 1.],
            state: [self.start.elapsed().as_secs_f32(), 0., 0., 0.],
            origin: [width as f32 * 0.5, height as f32 * 0.5, 0., 0.],
        };
        let stride = (width * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("canvas frame readback buffer"),
            size: stride as u64 * height as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("MiRef frame readback"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_immediates(0, bytemuck::bytes_of(&camera));
            pass.set_bind_group(0, &gpu_batch.bind, &[]);
            pass.set_vertex_buffer(0, gpu_batch.vertices.slice(..));
            pass.set_bind_group(1, &picture.nearest, &[]);
            pass.draw(0..6, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(height),
                },
            },
            target.size(),
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        readback.slice(..).map_async(wgpu::MapMode::Read, move |result| { let _ = tx.send(result); });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mapped = readback.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        let convert_p3 = use_p3() && !key.starts_with("video:");
        for row in mapped.chunks_exact(stride as usize) {
            for pixel in row[..width as usize * 4].chunks_exact(4) {
                let a = pixel[3] as u32;
                let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
                let rgb = [un(pixel[2]), un(pixel[1]), un(pixel[0])];
                let rgb = if convert_p3 { p3_to_srgb(rgb) } else { rgb };
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], pixel[3]]);
            }
        }
        drop(mapped);
        readback.unmap();
        encode_rgba_png(width, height, rgba)
    }

    /// Extracts the current displayed frame of a GIF, animated WebP, or video node as PNG bytes.
    pub(crate) fn extract_media_frame(&mut self, scene: &Scene, board: &Board, item_id: &str) -> Result<Vec<u8>, String> {
        let node_id = item_id.parse::<u32>().map_err(|_| format!("Invalid media node id: {item_id}"))?;
        let entry = scene.nodes.get(&node_id).ok_or_else(|| "Media node is not in the scene".to_string())?;
        let Content::Image(image) = &entry.content else {
            return Err("Scene node is not a media item".into());
        };
        if picture_of(&image.source) != image.source {
            return Err("The picture is not loaded yet".into()); // only a stand-in is here
        }
        if image.media == 2 {
            let key = format!("video:{node_id}");
            if let Some(video) = self.videos.get(&node_id)
                && let Some(pixels) = video.frame()
            {
                self.upload(key.clone(), pixels);
            }
            if self.textures.contains_key(&key) {
                return self.readback_texture_png(&key);
            }
            if let Some(path) = self.blob(board, &image.source) {
                let side = image.native[0].max(image.native[1]).clamp(1, 4096);
                let pixels = video::poster(&path, side)?;
                return encode_pixels_png(&pixels, use_p3());
            }
            if let Some(key) = self.image_keys.get(&node_id).cloned()
                && self.textures.contains_key(&key)
            {
                return self.readback_texture_png(&key);
            }
            return Err("Video frame is unavailable".into());
        }
        let frame = if let Some(gif) = self.gifs.get(&node_id) {
            gif.index
        } else if let Some(cmd) = self.media.get(&node_id) {
            cmd.seek.unwrap_or(cmd.time).max(0.0).round() as usize
        } else {
            0
        };
        if let Some(path) = self.blob(board, &image.source) {
            let side = image.native[0].max(image.native[1]).clamp(1, 16384);
            let (pixels, _, _) = raster::decode_image(&path, side, frame)?;
            return encode_pixels_png(&pixels, use_p3());
        }
        if let Some(key) = self.image_keys.get(&node_id).cloned()
            && self.textures.contains_key(&key)
        {
            return self.readback_texture_png(&key);
        }
        Err("Media frame is unavailable".into())
    }

    pub(crate) fn release_idle(&mut self) {
        self.multisample_target = None;
        // No intermediate render targets or CPU pixel cache are retained. Poll once
        // to retire completed queue staging allocations, then sleep without polling.
        let _ = self.device.poll(wgpu::PollType::Poll);
        self.failures.shrink_to_fit();
        media::release_memory();
    }
}

/// Headless GPU renderer for offscreen export and automated acceptance checks.
pub struct Offscreen {
    gpu: Gpu,
    scene: Scene,
    mailbox: Arc<Mailbox>,
}

impl Offscreen {
    /// Creates an offscreen renderer with synchronous glyph generation (matches PNG export).
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            gpu: Gpu::new(None)?,
            scene: Scene::default(),
            mailbox: Arc::new(Mailbox::default()),
        })
    }
    /// Creates an offscreen renderer backed by background glyph workers and the live inline budget.
    pub fn new_async() -> Result<Self, String> {
        let mut this = Self::new()?;
        this.gpu.glyphs = Some(Glyphs::new(Some(this.mailbox.clone())));
        Ok(this)
    }
    /// Creates a worker-backed renderer with a fixed inline budget for acceptance checks.
    pub fn new_async_with_budget(inline_budget: Duration) -> Result<Self, String> {
        let mut this = Self::new()?;
        this.gpu.glyphs = Some(Glyphs::with_budget(Some(this.mailbox.clone()), inline_budget));
        Ok(this)
    }
    pub fn set_bounds(&mut self, bounds: Bounds) { self.gpu.set_bounds(bounds); }
    pub fn set_text_mode(&mut self, mode: TextMode) { self.gpu.set_text_mode(mode); }
    pub fn text_mode(&self) -> TextMode { self.gpu.text_mode() }
    pub fn set_performance_mode(&mut self, mode: PerfMode) { self.gpu.set_performance_mode(mode); }
    pub fn performance_mode(&self) -> PerfMode { self.gpu.performance_mode() }
    pub fn set_screen_color_profile(&mut self, on: bool) { self.gpu.set_screen_color_profile(on); }
    pub fn screen_color_profile(&self) -> bool { self.gpu.screen_color_profile() }
    pub fn set_media(&mut self, commands: Vec<Media>) { self.gpu.set_media(commands); }
    pub fn extract_media_frame(&mut self, board: &Board, item_id: &str) -> Result<Vec<u8>, String> {
        self.gpu.extract_media_frame(&self.scene, board, item_id)
    }
    pub fn apply(&mut self, packet: &[u8]) -> Result<(), Error> {
        let frame = decode(packet)?;
        self.scene.apply(frame)
    }
    /// Decodes and applies `packet` with all `Content::Text` ops stripped (for background-only export diffs).
    pub fn apply_without_text(&mut self, packet: &[u8]) -> Result<(), Error> {
        let mut frame = decode(packet)?;
        frame.ops.retain(|op| !matches!(op, Op::Content(_, Content::Text(_))));
        self.scene.apply(frame)
    }
    pub fn step_media(&mut self, board: &Board) -> bool {
        self.gpu.update_media(&self.scene, board, self.mailbox.clone()).0
    }
    /// Processes the latest scene move, advances past the 180 ms camera-settle window, and runs `update_media`.
    pub fn settle(&mut self, board: &Board) -> bool {
        self.step_media(board);
        self.gpu.camera_changed = Instant::now() - Duration::from_secs(1);
        self.step_media(board)
    }
    /// Renders the retained scene at the current bounds (`width * dpr` x `height * dpr`) into an RGBA8 image.
    pub fn render_frame(&mut self) -> Result<RenderedImage, String> {
        let (width, height) = (self.gpu.config.width.max(1), self.gpu.config.height.max(1));
        self.gpu.read_pixels(&self.scene, width, height)
    }
    /// Renders the retained scene via the PNG export path (synchronous media + header dimensions).
    pub fn export(&mut self, board: &Board) -> Result<RenderedImage, String> {
        self.gpu.export(&self.scene, board)
    }
    pub fn stats(&self) -> Stats {
        let mut s = self.gpu.stats();
        s.nodes = self.scene.nodes.len();
        s
    }
    pub fn rebuilds(&self) -> u64 { self.gpu.rebuilds }
    /// Counts `(text_textures, glyph_page_textures)` currently allocated in the GPU texture map.
    pub fn texture_counts(&self) -> (usize, usize) {
        let text = self.gpu.textures.keys().filter(|k| k.starts_with("text:")).count();
        let glyphs = self.gpu.textures.keys().filter(|k| k.starts_with("glyphs:")).count();
        (text, glyphs)
    }
    pub fn glyphs_pending(&self) -> bool {
        self.gpu.glyphs.as_ref().is_some_and(|g| g.pending())
    }
    /// Waits on the render mailbox condvar until all queued background glyph cells have been inserted.
    pub fn wait_for_glyphs(&mut self, board: &Board, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.step_media(board);
            if !self.glyphs_pending() { return true; }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { return false; };
            let _ = self.mailbox.receive(Some(remaining));
        }
    }
    pub fn scene(&self) -> &Scene { &self.scene }
}

/// Pixels the image decoder holds while decoding: the whole source, unless its size is still unknown.
fn decode_cost(native: [u32;2], side: u32) -> u64 {
    let [w,h] = if native[0] < 16384 && native[1] < 16384 { native } else { [side,side] };
    (w.max(1) as u64*h.max(1) as u64*4).min(256*1024*1024)
}

#[cfg(target_os = "macos")]
fn replace_level(texture: &RawTexture, level: usize, part: &Pixels) {
    let region = MTLRegion { origin:MTLOrigin { x:0,y:0,z:0 },size:MTLSize { width:part.width as usize,height:part.height as usize,depth:1 } };
    let Some(bytes) = std::ptr::NonNull::new(part.bytes.as_ptr() as *mut std::ffi::c_void) else { return; };
    // `bytes` holds width*height*4 bytes and the region lies inside this level.
    unsafe { texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region,level,bytes,part.width as usize*4); }
}

#[cfg(target_os = "macos")]
fn replace_rect(texture: &RawTexture, x: u32, y: u32, width: u32, height: u32, bytes: &[u8]) {
    if width == 0 || height == 0 { return; }
    let region = MTLRegion { origin:MTLOrigin { x:x as usize,y:y as usize,z:0 },size:MTLSize { width:width as usize,height:height as usize,depth:1 } };
    let Some(ptr) = std::ptr::NonNull::new(bytes.as_ptr() as *mut std::ffi::c_void) else { return; };
    // `bytes` holds width*height*4 bytes and the region lies inside the PAGE x PAGE level 0 texture.
    unsafe { texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region,0,ptr,width as usize*4); }
}

fn shared_buffer(device: &wgpu::Device, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let map = if device.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) {
        wgpu::BufferUsages::MAP_WRITE
    } else {
        wgpu::BufferUsages::empty()
    };
    let buffer = device.create_buffer(&wgpu::BufferDescriptor { label:Some(label),size:bytes.len().max(4) as u64,usage:usage|map,mapped_at_creation:true });
    buffer.get_mapped_range_mut(..bytes.len() as u64).expect("buffer is mapped at creation").copy_from_slice(bytes);
    buffer.unmap();
    buffer
}

fn multiply_tint(a: u32,b: u32) -> u32 {
    (0..4).fold(0,|value,i| { let shift = 24-i*8; value | ((((a >> shift) & 255)*((b >> shift) & 255)+127)/255 << shift) })
}

fn tessellate(paths: &[Subpath], holes: bool, fill: u32, stroke: u32, width: f32, feather_fill: bool) -> Vec<(Vec<PathVertex>,u32,bool)> {
    use lyon_tessellation::{path::Path,math::point,FillOptions,FillRule,FillTessellator,StrokeOptions,StrokeTessellator,BuffersBuilder,VertexBuffers,FillVertex,StrokeVertex};
    let mut builder = Path::builder();
    for path in paths {
        if let Some(first) = path.points.first() {
            builder.begin(point(first[0],first[1]));
            for p in path.points.iter().skip(1) { builder.line_to(point(p[0],p[1])); }
            builder.end(path.closed);
        }
    }
    let path = builder.build(); let mut result = Vec::new();
    if fill & 255 != 0 {
        let mut geometry: VertexBuffers<[f32;2],u32> = VertexBuffers::new();
        if FillTessellator::new().tessellate_path(&path,&FillOptions::default().with_fill_rule(if holes { FillRule::EvenOdd } else { FillRule::NonZero }),
            &mut BuffersBuilder::new(&mut geometry,|v: FillVertex| v.position().to_array())).is_ok() {
            let points = if feather_fill {
                feather(&geometry.vertices, &geometry.indices)
            } else {
                geometry.indices.iter().map(|&i| (geometry.vertices[i as usize], 1., [0.; 2])).collect()
            };
            result.push((points, fill, false));
        }
    }
    if stroke & 255 != 0 && width > 0. {
        let mut geometry: VertexBuffers<[f32;2],u32> = VertexBuffers::new();
        if StrokeTessellator::new().tessellate_path(&path,&StrokeOptions::default().with_line_width(width),
            &mut BuffersBuilder::new(&mut geometry,|v: StrokeVertex| v.position().to_array())).is_ok() {
            result.push((feather(&geometry.vertices,&geometry.indices),stroke,true));
        }
    }
    result
}

// Extract only the tessellated boundary, including holes. Shared triangle edges
// stay opaque, so a transparent fill has no seams from internal triangulation.
fn feather(vertices: &[[f32;2]], indices: &[u32]) -> Vec<PathVertex> {
    let mut edges: HashMap<(u32,u32),(u32,u32,usize,[f32;2])> = HashMap::new();
    for triangle in indices.chunks_exact(3) {
        let a = vertices[triangle[0] as usize]; let b = vertices[triangle[1] as usize]; let c = vertices[triangle[2] as usize];
        let sign = ((b[0]-a[0])*(c[1]-a[1])-(b[1]-a[1])*(c[0]-a[0])).signum();
        for (a,b) in [(triangle[0],triangle[1]),(triangle[1],triangle[2]),(triangle[2],triangle[0])] {
            let p = vertices[a as usize]; let q = vertices[b as usize];
            let length = (q[0]-p[0]).hypot(q[1]-p[1]).max(1e-20);
            let normal = [(q[1]-p[1])/length*sign,-(q[0]-p[0])/length*sign];
            edges.entry((a.min(b),a.max(b))).and_modify(|e| e.2 += 1).or_insert((a,b,1,normal));
        }
    }
    let mut normals = vec![[0f32;2];vertices.len()];
    for &(a,b,count,normal) in edges.values() { if count == 1 { for id in [a,b] { normals[id as usize][0] += normal[0]; normals[id as usize][1] += normal[1]; } } }
    for normal in &mut normals {
        let length = normal[0].hypot(normal[1]);
        if length > 1e-10 { normal[0] /= length; normal[1] /= length; }
    }
    let mut points:Vec<_> = indices.iter().map(|&i| (vertices[i as usize],1.,normals[i as usize])).collect();
    for &(a,b,count,_) in edges.values() {
        if count != 1 { continue; }
        for (id,coverage) in [(a,1.),(b,1.),(a,0.),(a,0.),(b,1.),(b,0.)] {
            points.push((vertices[id as usize],coverage,normals[id as usize]));
        }
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_margin_extends_half_a_viewport_on_each_axis() {
        let viewport = WorldBounds::rect(0., 0., 100., 80.);
        let margin = viewport_margin(viewport);
        for (x, y, expected) in [
            (99., 79., ViewportProximity::Visible),
            (-51., 20., ViewportProximity::Near),
            (-52., 20., ViewportProximity::Offscreen),
            (150., 20., ViewportProximity::Near),
            (151., 20., ViewportProximity::Offscreen),
            (10., -41., ViewportProximity::Near),
            (10., -42., ViewportProximity::Offscreen),
            (10., 120., ViewportProximity::Near),
            (10., 121., ViewportProximity::Offscreen),
        ] {
            assert_eq!(viewport_proximity(WorldBounds::rect(x, y, 1., 1.), viewport, margin), expected);
        }
    }

    #[test]
    fn mip_side_stays_stable_during_pan_and_small_zoom_changes() {
        let mut lod = ImageLod::default();
        for (needed, fair, expected) in [
            (500., 540., 512),
            (500., 500., 512), // More images enter the viewport.
            (520., 600., 512), // A small zoom crosses the nominal rounding threshold.
            (500., 350., 256),
            (500., 511., 256), // Recovery waits until the larger mip fits in full.
            (500., 512., 512), // Panning into open space restores quality at the same zoom.
            (570., 1800., 1024),
            (500., 1800., 1024),
            (440., 1800., 512),
        ] {
            assert_eq!(lod.update(needed, 4096, fair), expected);
        }
    }

    #[test]
    fn mip_shrinks_when_the_fair_share_falls_below_half_its_byte_cost() {
        let mut lod = ImageLod::default();
        let half_byte_cost_side = 512. * std::f64::consts::FRAC_1_SQRT_2;
        assert_eq!(lod.update(500., 4096, 512.), 512);
        assert_eq!(lod.update(500., 4096, half_byte_cost_side + 0.01), 512);
        assert_eq!(lod.update(500., 4096, half_byte_cost_side - 0.01), 256);
    }
    #[test]
    fn short_side_ratio_stays_in_unit_range_for_unknown_and_real_sizes() {
        assert_eq!(short_side_ratio([16384, 16384]), 1.);
        assert_eq!(short_side_ratio([800, 400]), 0.5);
        assert_eq!(short_side_ratio([0, 0]), 1e-4);
    }
    #[test]
    fn a_smaller_decode_is_filed_under_the_side_the_next_frame_asks_for() {
        assert_eq!(canonical_key("blob:a@2048#0", 640), "blob:a@640#0");
        assert_eq!(canonical_key("blob:a@2048", 640), "blob:a@640");
        assert_eq!(canonical_key("blob:a", 640), "blob:a");
    }
    #[test]
    fn a_source_with_a_hash_or_at_sign_keeps_its_own_textures() {
        // Sources are opaque: a `#` or `@` inside one must not be read as the frame or side suffix.
        assert_eq!(canonical_key("blob:a#1@2048#0", 640), "blob:a#1@640#0");
        assert_eq!(canonical_key("blob:a@2x@2048#3", 640), "blob:a@2x@640#3");
        assert_eq!(key_source("blob:a#1@2048#0"), "blob:a#1");
        assert_eq!(key_source("blob:a@2x@1024#0"), "blob:a@2x");
        // The old prefix test took another item's texture for `blob:a`; the exact source does not.
        assert_ne!(key_source("blob:a@2x@1024#0"), "blob:a");
        assert_eq!(key_source("video:abc"), "video:abc");
    }
    #[test]
    fn a_decoded_still_does_not_reset_another_gifs_frame_count() {
        let now = Instant::now();
        let mut gifs: HashMap<u32,Gif> = HashMap::new();
        gifs.insert(1,Gif { index:2,count:9,delay:0.05,due:now,source:"blob:gif".into() });
        // A source may itself contain `@`; the rightmost split takes the side suffix.
        gifs.insert(2,Gif { index:0,count:4,delay:0.1,due:now,source:"blob:a@2x".into() });

        // A still image's `#0` decode belongs to no animation and must not touch either count.
        note_decoded_frame(&mut gifs,"blob:still@2048#0",0.1,1,now);
        assert_eq!((gifs[&1].count,gifs[&1].index),(9,2),"the animation keeps its frame count");
        assert_eq!(gifs[&2].count,4);

        // The animation's own frame carries its count and delay, and only for its source.
        note_decoded_frame(&mut gifs,"blob:gif@2048#2",0.04,9,now);
        assert_eq!((gifs[&1].delay,gifs[&1].count),(0.04,9));
        assert_eq!(gifs[&2].delay,0.1);
        note_decoded_frame(&mut gifs,"blob:a@2x@1024#0",0.2,4,now);
        assert_eq!((gifs[&2].delay,gifs[&2].count),(0.2,4));
    }

    #[test]
    fn shaders_validate_without_a_gpu() {
        for source in [include_str!("canvas.wgsl")] {
            let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}",e.emit_to_string(source)));
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(),naga::valid::Capabilities::IMMEDIATES).validate(&module).unwrap();
        }
    }
    #[test]
    fn zoom_reuses_older_text_raster_until_the_budget_allows_a_new_one() {
        let (exact, older) = (Some("text:1:0:0:2.000000".to_owned()), Some("text:1:0:0:1.000000".to_owned()));
        assert_eq!(pick_text(exact.clone(), older.clone(), true, true), TextPick::Exact(exact.unwrap()));
        // Moving (deadline now) or a still frame past its budget: draw the older raster, owe a new one.
        assert_eq!(pick_text(None, older.clone(), true, false), TextPick::Older(older.clone().unwrap()));
        assert_eq!(pick_text(None, older, false, false), TextPick::Raster);
        // A run never rastered (new in view, or only clipped parts before) rasters within the budget, then waits.
        assert_eq!(pick_text(None, None, true, false), TextPick::Raster);
        assert_eq!(pick_text(None, None, true, true), TextPick::Later);
    }
    #[test]
    fn only_camera_or_window_changes_count_as_motion() {
        let mut scene = Scene::default();
        let node = |id, parent, x: f64| Node { id, parent, kind: 0, visible: true, z: 0., order: id,
            transform: Transform([1.,0.,0.,1.,x,0.]), alpha: 1., tint: u32::MAX };
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.ops = vec![Op::Node(node(1,0,0.)),Op::Node(node(2,1,0.)),Op::Node(node(3,2,0.)),Op::Node(node(4,2,0.))];
        scene.apply(frame.clone()).unwrap();
        frame.ops = vec![Op::Node(node(2,1,5.))];
        scene.apply(frame.clone()).unwrap();
        let bounds = Bounds { width: 100., height: 100., dpr: 2. };
        let still = View::of(&scene,bounds);
        // Dragging an item (another node under the camera) is not camera motion.
        frame.ops = vec![Op::Node(Node { kind: 1, ..node(4,2,9.) })];
        scene.apply(frame.clone()).unwrap();
        assert!(View::of(&scene,bounds) == still);
        frame.ops = vec![Op::Node(node(2,1,6.))];
        scene.apply(frame).unwrap();
        assert!(View::of(&scene,bounds) != still);
        assert!(View::of(&scene,Bounds { dpr: 1., ..bounds }) != View::of(&scene,bounds));
    }
    #[test]
    fn raster_text_is_refreshed_when_the_camera_zoom_settles() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping raster zoom test: {error}"); return; }
        };
        gpu.set_text_mode(TextMode::Raster);
        gpu.set_bounds(Bounds { width: 256., height: 144., dpr: 1. });
        let board = Board::default();
        let mailbox = Arc::new(Mailbox::default());
        let mut scene = Scene::default();
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();

        // The desktop world is a root group. Other scene producers can nest their world below a stage.
        for parent in [0, 100] {
            let camera = |zoom| Node {
                id: 1, parent, kind: 0, visible: true, z: 0., order: 0,
                transform: Transform([zoom, 0., 0., zoom, 0., 0.]), alpha: 1., tint: u32::MAX,
            };
            frame.ops = vec![Op::Reset];
            if parent != 0 {
                frame.ops.push(Op::Node(Node { id: parent, parent: 0, ..camera(1.) }));
            }
            frame.ops.extend([
                Op::Node(camera(0.5)),
                Op::Node(Node { id: 2, parent: 1, kind: 3, ..camera(1.) }),
                Op::Content(2, Content::Text(vec![TextRun {
                    text: "Zoom".into(), family: "Open Sans".into(), size: 16.,
                    weight: 400, italic: false, color: u32::MAX, spacing: 0., x: 4., baseline: 20.,
                }])),
            ]);
            scene.apply(frame.clone()).unwrap();
            frame.ops = vec![Op::Node(camera(1.))];
            scene.apply(frame.clone()).unwrap();
            assert_eq!(scene.camera, (parent != 0).then_some(1));
            gpu.update_media(&scene, &board, mailbox.clone());
            gpu.rebuild(&scene);
            let revision = scene.content_revision;
            let run = format!("text:2:{}:0:", scene.nodes[&2].revision);
            let raster_key = |scale: f64| format!("{run}{scale:.6}:");
            let original = gpu.text_live.iter().find(|key| key.starts_with(&raster_key(1.)))
                .expect("live raster at 100%").clone();
            let original_bytes = gpu.textures[&original].bytes;

            frame.ops = vec![Op::Node(camera(4.))];
            scene.apply(frame.clone()).unwrap();
            assert_eq!(scene.content_revision, revision);
            gpu.update_media(&scene, &board, mailbox.clone());
            gpu.rebuild(&scene);
            assert!(gpu.text_live.contains(&original), "keep the old raster during the zoom");

            gpu.camera_changed = Instant::now() - Duration::from_secs(1);
            assert!(gpu.update_media(&scene, &board, mailbox.clone()).0, "settled zoom must request a redraw");
            gpu.rebuild(&scene);
            let refreshed = gpu.text_live.iter().find(|key| key.starts_with(&raster_key(4.)))
                .expect("live raster at 400%");
            assert!(gpu.textures[refreshed].bytes > original_bytes);
        }
    }
    #[test]
    fn export_filled_rect_pixels() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping offscreen export: {error}"); return; }
        };
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.header.width = 13.; frame.header.height = 11.; frame.header.dpr = 1.; frame.header.clear = 0;
        frame.ops = vec![
            Op::Node(Node { id: 1, parent: 0, kind: 1, visible: true, z: 0., order: 0,
                transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(1, Content::Graphics(vec![Draw { geometry: Geometry::Rect([2., 2., 8., 6.]),
                fill: 0x4080c080, stroke: 0, stroke_width: 0. }])),
        ];
        let mut scene = Scene::default(); scene.apply(frame).unwrap();
        let image = gpu.export(&scene, &Board::default()).unwrap();
        assert_eq!((image.width, image.height, image.rgba.len()), (13, 11, 13 * 11 * 4));
        assert_eq!(&image.rgba[..4], &[0, 0, 0, 0]);
        let center = (5 * 13 + 6) * 4;
        // Exports come back as sRGB whichever space the screen renders in.
        let expected = [64, 128, 192, 128];
        for (got, want) in image.rgba[center..center + 4].iter().zip(expected) {
            assert!(got.abs_diff(want) <= 2, "export pixel {:?}", &image.rgba[center..center + 4]);
        }
    }

    #[test]
    fn filled_path_uses_multisampled_aa_without_feather_displacement() {
        let paths = vec![Subpath {
            closed: true,
            points: vec![[10., 10.], [50., 10.], [50., 50.], [10., 50.]],
        }];
        let draw = Draw { geometry: Geometry::Path { holes: false, paths }, fill: 0xfdd2_0aff, stroke: 0, stroke_width: 0. };
        let mut build = Build::default();
        Gpu::build_graphics(&mut build, Shape::zeroed(), std::slice::from_ref(&draw), 1., u32::MAX);
        assert!(build.multisampled);
        assert!(build.vertices.iter().all(|v| v.edge == 1. && v.normal == [0.; 2]));
    }

    #[test]
    fn dump_stickers_gpu_offscreen_when_requested() {
        let dump = std::env::var_os("MIREF_DUMP_STICKERS").is_some();
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping sticker GPU readback: {error}"); return; }
        };
        let mut scene = Scene::default();
        let mut render_one = |gpu: &mut Gpu, key: &str, px: u32| -> Option<RenderedImage> {
            let scale = px as f64 / 120.0;
            let draws: Vec<Draw> = ref_core::sticker::pieces(key).into_iter().map(|p| {
                let paths = p.paths.into_iter().map(|(closed, pts)| Subpath {
                    closed,
                    points: pts.into_iter().map(|q| [(q[0] * scale) as f32, (q[1] * scale) as f32]).collect(),
                }).collect();
                Draw {
                    geometry: Geometry::Path { holes: false, paths },
                    fill: p.fill,
                    stroke: p.stroke,
                    stroke_width: (p.width * scale) as f32,
                }
            }).collect();
            let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
            (frame.header.width, frame.header.height, frame.header.dpr, frame.header.clear) =
                (px as f32, px as f32, 1., 0x2d2d_32ff);
            frame.ops = vec![
                Op::Node(Node { id: 1, parent: 0, kind: 1, visible: true, z: 0., order: 0,
                    transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
                Op::Content(1, Content::Graphics(draws)),
            ];
            // Reuse one Scene so content_revision increments on every sticker render.
            scene.apply(frame).unwrap();
            gpu.export(&scene, &Board::default()).ok()
        };
        // Always verify MSAA anti-aliasing on a diagonal sticker edge (intermediate coverage pixels).
        let fire = render_one(&mut gpu, "fire", 160).expect("fire render");
        let bg = [0x2du8, 0x2d, 0x32];
        let white = [0xffu8, 0xff, 0xff];
        let blended = fire.rgba.chunks_exact(4).filter(|p| {
            let near_bg = p[0].abs_diff(bg[0]) <= 3 && p[1].abs_diff(bg[1]) <= 3 && p[2].abs_diff(bg[2]) <= 3;
            let near_w = p[0].abs_diff(white[0]) <= 3 && p[1].abs_diff(white[1]) <= 3 && p[2].abs_diff(white[2]) <= 3;
            // Gray pixels between the dark background and white outer border indicate AA coverage.
            !near_bg && !near_w && p[0].abs_diff(p[1]) <= 10 && p[1].abs_diff(p[2]) <= 12 && p[0] > 60 && p[0] < 240
        }).count();
        assert!(blended >= 40, "expected anti-aliased sticker outer edge, found only {blended} blended pixels");

        if !dump { return; }
        let out_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sticker-check");
        std::fs::create_dir_all(&out_dir).unwrap();
        for (key, _, _) in ref_core::sticker::STICKERS {
            for (pct, px) in [(100u32, 160u32), (400, 640), (1600, 2560)] {
                let img = render_one(&mut gpu, key, px).expect("sticker render");
                let png_bytes = encode_rgba_png(img.width, img.height, img.rgba).expect("encode png");
                std::fs::write(out_dir.join(format!("gpu_{key}_{pct}.png")), png_bytes).unwrap();
            }
        }
    }

    #[test]
    fn markup_render_offscreen_highlighter_has_single_alpha_at_joins_and_edges() {
        let centerline = vec![[12., 24.25], [24., 24.25], [37., 24.25], [49., 24.25],
            [50., 24.35], [53., 25.2], [57., 27.1], [60., 30.], [61., 33.], [61., 64.],
            [61., 36.], [44., 20.], [28., 15.]];
        let paths = ref_core::markup::highlighter_outline(&[centerline], 16.)
            .into_iter().map(|points| Subpath { closed: true, points }).collect();
        let draw = Draw { geometry: Geometry::WindingPath(paths), fill: 0x7fa4ff73, stroke: 0, stroke_width: 0. };
        let mut build = Build::default();
        Gpu::build_graphics(&mut build, Shape::zeroed(), std::slice::from_ref(&draw), 1., u32::MAX);
        assert!(build.multisampled);
        assert_eq!(build.shapes.len(), 1);
        assert!(build.vertices.iter().all(|v| v.edge == 1. && v.normal == [0.; 2]));

        // Check the same subpixel locations as the offscreen test without requiring an adapter.
        let samples = [[0.375, 0.125], [0.875, 0.375], [0.125, 0.625], [0.625, 0.875]];
        let coverage = |x: f32, y: f32| {
            samples.iter().map(|&[dx, dy]| {
                let (x, y) = (x + dx, y + dy);
                let inside = build.vertices.chunks_exact(3).filter(|vertices| {
                    let [a, b, c] = [vertices[0].point, vertices[1].point, vertices[2].point];
                    let side = |p: [f32; 2], q: [f32; 2]| {
                        (q[0] - p[0]) * (y - p[1]) - (q[1] - p[1]) * (x - p[0])
                    };
                    let sides = [side(a, b), side(b, c), side(c, a)];
                    sides.iter().all(|&d| d > 0.) || sides.iter().all(|&d| d < 0.)
                }).count();
                assert!(inside <= 1, "overlapping triangles at ({x}, {y})");
                inside
            }).sum::<usize>()
        };
        let fully_covered = [(14, 24), (14, 17), (55, 28), (61, 45), (68, 45), (61, 57)];
        for (x, y) in fully_covered {
            assert_eq!(coverage(x as f32, y as f32), 4, "fully covered pixel at ({x}, {y})");
        }
        assert!((1..4).contains(&coverage(14., 16.)));

        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping highlighter GPU readback: {error}"); return; }
        };
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        (frame.header.width, frame.header.height, frame.header.dpr, frame.header.clear) = (80., 80., 1., 0);
        frame.ops = vec![
            Op::Node(Node { id: 1, parent: 0, kind: 1, visible: true, z: 0., order: 0,
                transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(1, Content::Graphics(vec![draw])),
        ];
        let mut scene = Scene::default();
        scene.apply(frame).unwrap();
        let rendered = gpu.export(&scene, &Board::default()).unwrap();
        let pixel = |x: usize, y: usize| {
            let offset = (y * rendered.width as usize + x) * 4;
            &rendered.rgba[offset..offset + 4]
        };
        let interior = pixel(14, 24);
        assert_eq!(interior[3], 115);
        for (x, y) in fully_covered {
            assert_eq!(pixel(x, y), interior, "fully covered pixel at ({x}, {y})");
        }
        let edge_alpha = pixel(14, 16)[3];
        assert!(edge_alpha > 0 && edge_alpha < 115, "partial coverage: {edge_alpha}");
        let max_alpha = rendered.rgba.chunks_exact(4).map(|pixel| pixel[3]).max();
        assert_eq!(max_alpha, Some(115), "ink accumulated on a seam or along the rim");
    }

    #[test]
    fn markup_render_lasso_placeholder_has_no_image_fade() {
        let image = Image {
            source_kind: 0, media: 0, source: "asset".into(), native: [1, 1],
            size: [20., 10.], crop: [0.25, 0.25, 0.5, 0.5], flags: 0x20,
            lasso: Some(vec![[0., 0.], [1., 0.], [0., 1.]]), adjust: None, radius: 0.,
        };
        let (placeholder, mesh) = Gpu::image_geometry(Shape::zeroed(), &image, false);
        assert_eq!(placeholder.params[1], 4.); // WGSL solid path mode.
        let (loaded, loaded_mesh) = Gpu::image_geometry(Shape::zeroed(), &image, true);
        assert_eq!(loaded.params[1], 5.);
        assert_eq!(loaded.uv, image.crop);
        let mesh = mesh.unwrap();
        assert!(mesh.iter().any(|&(p, coverage, _)| p == [20., 0.] && coverage == 1.));
        assert_eq!(mesh.len(), loaded_mesh.unwrap().len());
    }

    #[test]
    fn markup_render_crop_color_after_p3_quantization() {
        // Opaque sRGB green rounds to these bytes in the Display P3 render target.
        assert_eq!(p3_to_srgb([117, 251, 76]), [3, 255, 0]);
    }

    #[test]
    fn markup_render_offscreen_shaped_crops() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping offscreen export: {error}"); return; }
        };
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.header.width = 48.;
        frame.header.height = 24.;
        frame.header.dpr = 1.;
        frame.header.clear = 0;
        let id = "a".repeat(64);
        for (node, x, flags, lasso) in [
            (1, 2., 0x10, None),
            (2, 26., 0x20, Some(vec![[0., 0.], [1., 0.], [0., 1.]])),
        ] {
            frame.ops.push(Op::Node(Node {
                id: node, parent: 0, kind: 1, visible: true, z: 0., order: node,
                transform: Transform([1., 0., 0., 1., x, 2.]), alpha: 1., tint: u32::MAX,
            }));
            frame.ops.push(Op::Content(node, Content::Image(crate::protocol::Image {
                source_kind: 0, media: 0, source: id.clone(), native: [1, 1],
                size: [20., 20.], crop: [0.25, 0.25, 0.5, 0.5], flags, lasso, adjust: None, radius: 0.,
            })));
        }
        let mut scene = Scene::default();
        scene.apply(frame).unwrap();
        let pixel = |image: &RenderedImage, x: usize, y: usize| {
            let i = (y * image.width as usize + x) * 4;
            <[u8; 4]>::try_from(&image.rgba[i..i + 4]).unwrap()
        };
        // An opaque green single-pixel PNG for the synchronous export path.
        let png: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1,
            0, 0, 0, 1, 8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65,
            84, 120, 156, 99, 96, 248, 207, 240, 31, 0, 4, 1, 1, 255, 113, 235, 71,
            229, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let root = std::env::temp_dir().join(format!("ref-canvas-crops-{}", std::process::id()));
        let blobs = root.join("_blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(id), png).unwrap();
        let rendered = gpu.export(&scene, &Board { root: root.clone(), ..Board::default() });
        std::fs::remove_dir_all(root).unwrap();
        let rendered = rendered.unwrap();
        for (inside, outside) in [([12, 12], [3, 3]), ([31, 7], [43, 19])] {
            let rgba = pixel(&rendered, inside[0], inside[1]);
            // The 8-bit Display P3 intermediate can round-trip saturated green with
            // three levels of red. Alpha is independent of that color conversion.
            assert!(rgba[0] <= 3 && rgba[1] >= 253 && rgba[2] <= 2 && rgba[3] == 255, "{rgba:?}");
            assert_eq!(pixel(&rendered, outside[0], outside[1]), [0; 4]);
        }
        let edge = pixel(&rendered, 35, 12);
        assert!((96..=160).contains(&edge[3]) && edge[1] >= 250, "{edge:?}");
    }
    #[test]
    fn image_adjust_shader_preserves_alpha_and_clamps_sharpness_at_crop_edges() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping offscreen export: {error}"); return; }
        };
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.header.width = 48.;
        frame.header.height = 24.;
        frame.header.dpr = 1.;
        frame.header.clear = 0;
        let adjust = ref_editor::ImageAdjust {
            exposure: 0.125, contrast: 0.25, highlights: -0.125, shadows: 0.375,
            saturation: -0.25, temperature: 0.25, tint: -0.25, sepia: 0.25,
            sharpness: 0.75, levels_black: 0.0625, levels_mid: 0.375, levels_white: 0.875,
        };
        let key = "adjust-golden";
        let row = [[240, 240, 240, 128], [64, 64, 64, 128], [96, 96, 96, 255],
            [0, 0, 0, 0], [128, 128, 128, 255], [240, 240, 240, 255]];
        let mut golden = row[1..5].concat();
        ref_core::color::apply_image_adjust_rgba(&mut golden, 4, 1, &adjust);
        let bytes: Vec<u8> = row.into_iter().flat_map(|[r, g, b, a]| {
            let [r, g, b, a] = color(u32::from_be_bytes([r, g, b, a]), 1., u32::MAX);
            [b, g, r, a].map(|c| (c * 255.).round() as u8)
        }).collect();
        gpu.upload(key.to_owned(), Pixels { width: 6, height: 4, bytes: bytes.repeat(4), mips: vec![] });
        gpu.textures.get_mut(key).unwrap().born = -1.;
        for (node, x, flags, lasso) in [
            (1, 2., 0x18, None),
            (2, 26., 0x28, Some(vec![[0., 0.], [0.8, 0.], [1., 1.], [0., 1.]])),
        ] {
            frame.ops.push(Op::Node(Node {
                id: node, parent: 0, kind: 1, visible: true, z: 0., order: node,
                transform: Transform([1., 0., 0., 1., x, 2.]), alpha: 1., tint: u32::MAX,
            }));
            frame.ops.push(Op::Content(node, Content::Image(Image {
                source_kind: 0, media: 0, source: key.into(), native: [6, 4],
                size: [20., 20.], crop: [1. / 6., 0., 4. / 6., 1.], flags,
                adjust: Some(adjust.parameters()), lasso, radius: 0.,
            })));
            gpu.image_keys.insert(node, key.to_owned());
        }
        let mut scene = Scene::default();
        scene.apply(frame).unwrap();
        gpu.set_bounds(Bounds { width: 48., height: 24., dpr: 1. });
        let image = gpu.read_pixels(&scene, 48, 24).unwrap();
        let pixel = |x: usize, y: usize| {
            let offset = (y * image.width as usize + x) * 4;
            <[u8; 4]>::try_from(&image.rgba[offset..offset + 4]).unwrap()
        };
        for x in [2, 26] {
            // At the first texel and its outer half, RGB taps must agree with the same CPU edge.
            for (column, texel) in [(0, 0), (1, 0), (2, 0), (7, 1)] {
                let actual = pixel(x + column, 11);
                let expected = &golden[texel * 4..texel * 4 + 4];
                for (got, want) in actual[..3].iter().zip(&expected[..3]) {
                    assert!(got.abs_diff(*want) <= 4, "pixel {actual:?}, expected {expected:?}");
                }
                // Column zero also lies in the ellipse's one-device-pixel coverage ramp.
                if column > 0 {
                    assert!(actual[3].abs_diff(expected[3]) <= 1, "pixel {actual:?}, expected {expected:?}");
                }
            }
            assert!(pixel(x + 12, 11)[3] <= 1);
            assert_eq!(pixel(x + 19, 3), [0; 4]);
        }
    }

    #[test]
    #[ignore = "Requires a usable GPU device; no host window is opened"]
    fn offscreen_shapes() {
        let mut gpu = Gpu::new(None).expect("GPU device");
        gpu.set_bounds(Bounds { width:64.,height:64.,dpr:1. });
        let mut scene = Scene::default();
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap(); frame.header.clear = 0;
        frame.ops = vec![Op::Node(Node { id:1,parent:0,kind:1,visible:true,z:0.,order:0,transform:Transform::IDENTITY,alpha:1.,tint:u32::MAX }),
            Op::Content(1,Content::Graphics(vec![Draw { geometry:Geometry::RoundRect([8.,8.,48.,48.],8.),fill:0xff0000ff,stroke:0,stroke_width:0. }]))];
        scene.apply(frame).unwrap();
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor { label:Some("canvas test"),size:wgpu::Extent3d { width:64,height:64,depth_or_array_layers:1 },
            mip_level_count:1,sample_count:1,dimension:wgpu::TextureDimension::D2,format:wgpu::TextureFormat::Bgra8Unorm,usage:wgpu::TextureUsages::RENDER_ATTACHMENT|wgpu::TextureUsages::COPY_SRC,view_formats:&[] });
        let commands = gpu.encode(&scene,&texture.create_view(&Default::default())); gpu.queue.submit([commands]);
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor { label:None,size:64*256,usage:wgpu::BufferUsages::MAP_READ|wgpu::BufferUsages::COPY_DST,mapped_at_creation:false });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(texture.as_image_copy(),wgpu::TexelCopyBufferInfo { buffer:&readback,layout:wgpu::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(256),rows_per_image:Some(64) } },texture.size());
        gpu.queue.submit([encoder.finish()]);
        let (tx,rx) = std::sync::mpsc::channel(); readback.slice(..).map_async(wgpu::MapMode::Read,move |r| { let _ = tx.send(r); });
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap(); rx.recv().unwrap().unwrap();
        let bytes = readback.slice(..).get_mapped_range().unwrap();
        assert_eq!(bytes[0..4],[0,0,0,0]);
        let center = 32*256+32*4; assert!(bytes[center+2] > 200 && bytes[center+3] == 255);
        assert!(bytes[(8*256+8*4)+3] < 64, "rounded corner must be outside");
    }
    #[test]
    fn wgsl_field_constants_match_ref_text() {
        assert_eq!(ref_text::field::PAGE, 1024);
        assert_eq!(ref_text::field::RANGE, 8.0);
        assert_eq!(ref_text::field::GUARD, 0.125);
        assert_eq!(ref_text::field::WEIGHT_BIAS, 0.016);
    }
    #[test]
    fn field_text_matches_reference_across_zooms_and_rotation() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU field text test: {error}"); return; }
        };
        gpu.set_text_mode(TextMode::Field);
        assert_eq!(gpu.text_mode(), TextMode::Field);
        let text = "AVWMZ4k Hamburgefonstiv";
        let size = 16.0f32;
        let dpr = 2.0f64;
        let style = ref_text::Style { family: "Open Sans".into(), size: f64::from(size), weight: 400, italic: false, spacing: 0. };

        for zoom in [0.25f64, 0.5, 1.0, 2.0, 4.0, 8.0] {
            let scale = zoom * dpr;
            let mask = ref_text::field::render(text, &style, scale, [-1e6, -1e6, 1e6, 1e6]).expect("reference mask");
            let pad = 8i32;
            let width = mask.width + (pad as u32) * 2;
            let height = mask.height + (pad as u32) * 2;
            let ox = (-mask.left + pad) as f64;
            let oy = (-mask.top + pad) as f64;

            let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
            frame.header.width = width as f32; frame.header.height = height as f32; frame.header.dpr = 1.; frame.header.clear = 0;
            frame.ops = vec![
                Op::Node(Node { id: 1, parent: 0, kind: 3, visible: true, z: 0., order: 0,
                    transform: Transform([scale, 0., 0., scale, ox, oy]), alpha: 1., tint: u32::MAX }),
                Op::Content(1, Content::Text(vec![TextRun {
                    text: text.into(), family: "Open Sans".into(), size, weight: 400, italic: false,
                    color: 0xffffffff, spacing: 0., x: 0., baseline: 0.,
                }])),
            ];
            let mut scene = Scene::default(); scene.apply(frame).unwrap();
            let image = gpu.export(&scene, &Board::default()).unwrap();
            assert_eq!((image.width, image.height), (width, height));

            let mut within = 0usize;
            let total = (mask.width * mask.height) as usize;
            let mut max_diff = 0u8;
            for my in 0..mask.height {
                for mx in 0..mask.width {
                    let gx = (mx as i32 + pad) as u32;
                    let gy = (my as i32 + pad) as u32;
                    let got = image.rgba[((gy * width + gx) * 4 + 3) as usize];
                    let want = mask.alpha[(my * mask.width + mx) as usize];
                    let diff = got.abs_diff(want);
                    max_diff = max_diff.max(diff);
                    if diff <= 3 { within += 1; }
                }
            }
            let ratio = within as f64 / total as f64;
            assert!(ratio >= 0.995, "zoom {zoom} (scale {scale}): {:.3}% within 3/255 (max diff {max_diff})", ratio * 100.0);
        }

        // 30-degree rotated node compared against `ref_text::field::coverage`.
        let zoom = 2.0f64;
        let theta = 30.0f64.to_radians();
        let (cos_t, sin_t) = (theta.cos(), theta.sin());
        let (width, height) = (560u32, 340u32);
        let (tx, ty) = (40.0f64, 60.0f64);
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.header.width = width as f32; frame.header.height = height as f32; frame.header.dpr = 1.; frame.header.clear = 0;
        frame.ops = vec![
            Op::Node(Node { id: 1, parent: 0, kind: 3, visible: true, z: 0., order: 0,
                transform: Transform([zoom * cos_t, zoom * sin_t, -zoom * sin_t, zoom * cos_t, tx, ty]), alpha: 1., tint: u32::MAX }),
            Op::Content(1, Content::Text(vec![TextRun {
                text: text.into(), family: "Open Sans".into(), size, weight: 400, italic: false,
                color: 0xffffffff, spacing: 0., x: 0., baseline: 0.,
            }])),
        ];
        let mut scene = Scene::default(); scene.apply(frame).unwrap();
        let image = gpu.export(&scene, &Board::default()).unwrap();

        let run = ref_text::quads::run_glyphs(text, &style);
        let mut cells = HashMap::new();
        for g in &run {
            cells.entry(g.key).or_insert_with(|| ref_text::field::generate(&g.face, g.key.glyph));
        }
        let mut acc = vec![0.0f32; (width * height) as usize];
        let inv_scale = 1.0 / (size * zoom as f32);
        let (cf, sf) = (cos_t as f32, sin_t as f32);
        for g in &run {
            let ref_text::field::Made::Cell(cell) = &cells[&g.key] else { continue };
            let tpp = cell.em * inv_scale;
            let jac = [(cf - sf * g.slant) * tpp, -sf * tpp, (sf + cf * g.slant) * tpp, cf * tpp];
            let (cw, ch) = (cell.width as f32, cell.height as f32);
            let (lx0, lx1) = (cell.left * size, (cell.left + cw / cell.em) * size);
            let (ly0, ly1) = (cell.top * size, (cell.top + ch / cell.em) * size);
            let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for (lx, ly) in [(lx0, ly0), (lx1, ly0), (lx0, ly1), (lx1, ly1)] {
                let nx = g.x + lx - ly * g.slant;
                let ny = g.y + ly;
                let sx = (zoom as f32) * (cf * nx - sf * ny) + tx as f32;
                let sy = (zoom as f32) * (sf * nx + cf * ny) + ty as f32;
                bx0 = bx0.min(sx); by0 = by0.min(sy); bx1 = bx1.max(sx); by1 = by1.max(sy);
            }
            let x0 = (bx0.floor() as i32).clamp(0, width as i32) as u32;
            let x1 = (bx1.ceil() as i32).clamp(0, width as i32) as u32;
            let y0 = (by0.floor() as i32).clamp(0, height as i32) as u32;
            let y1 = (by1.ceil() as i32).clamp(0, height as i32) as u32;
            for iy in y0..y1 {
                let dy = iy as f32 + 0.5 - ty as f32;
                for ix in x0..x1 {
                    let dx = ix as f32 + 0.5 - tx as f32;
                    let lx = (dx * cf + dy * sf) / (zoom as f32);
                    let ly = (-dx * sf + dy * cf) / (zoom as f32);
                    let y_em = (ly - g.y) / size;
                    let x_em = (lx - g.x) / size + y_em * g.slant;
                    let u = (x_em - cell.left) * cell.em;
                    let v = (y_em - cell.top) * cell.em;
                    if u < 0.0 || u > cw || v < 0.0 || v > ch { continue; }
                    let c = ref_text::field::coverage(cell, [u, v], jac, g.bold);
                    if c > 0.0 {
                        let dst = &mut acc[(iy * width + ix) as usize];
                        *dst = *dst + c * (1.0 - *dst);
                    }
                }
            }
        }
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0u32, 0u32);
        for iy in 0..height {
            for ix in 0..width {
                let idx = (iy * width + ix) as usize;
                let got = image.rgba[idx * 4 + 3];
                let want = (acc[idx].clamp(0.0, 1.0) * 255.0).round() as u8;
                if got > 0 || want > 0 {
                    min_x = min_x.min(ix); min_y = min_y.min(iy);
                    max_x = max_x.max(ix); max_y = max_y.max(iy);
                }
            }
        }
        assert!(max_x > min_x && max_y > min_y, "rotated text produced no ink");
        let (mut within, mut total, mut max_diff) = (0usize, 0usize, 0u8);
        for iy in min_y.saturating_sub(2)..=(max_y + 2).min(height - 1) {
            for ix in min_x.saturating_sub(2)..=(max_x + 2).min(width - 1) {
                let idx = (iy * width + ix) as usize;
                let got = image.rgba[idx * 4 + 3];
                let want = (acc[idx].clamp(0.0, 1.0) * 255.0).round() as u8;
                let diff = got.abs_diff(want);
                max_diff = max_diff.max(diff);
                if diff <= 3 { within += 1; }
                total += 1;
            }
        }
        let ratio = within as f64 / total as f64;
        assert!(ratio >= 0.995, "rotated 30 deg: {:.3}% within 3/255 (max diff {max_diff})", ratio * 100.0);
    }
    #[test]
    fn shapes_and_images_byte_identical_in_both_modes_and_mode_switch_cleans_up() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU parity test: {error}"); return; }
        };
        let root = std::env::temp_dir().join(format!("ref-canvas-mode-parity-{}", std::process::id()));
        let hash = "0123456789abcdef".repeat(4);
        std::fs::create_dir_all(root.join("_blobs")).unwrap();
        // Minimal 4x4 uncompressed 24-bit BMP.
        let mut bmp = Vec::with_capacity(102);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&102u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&4i32.to_le_bytes());
        bmp.extend_from_slice(&4i32.to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&48u32.to_le_bytes());
        bmp.extend_from_slice(&[0u8; 16]);
        for y in 0..4u8 {
            for x in 0..4u8 {
                bmp.extend_from_slice(&[40 + x * 50, 80 + y * 40, 200 - x * 30]);
            }
        }
        std::fs::write(root.join("_blobs").join(&hash), &bmp).unwrap();
        let board = Board { root: root.clone(), ..Board::default() };

        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.header.width = 96.; frame.header.height = 64.; frame.header.dpr = 1.; frame.header.clear = 0x181c22ff;
        frame.ops = vec![
            Op::Node(Node { id: 1, parent: 0, kind: 4, visible: true, z: 0., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(1, Content::Grid(Grid { style: 1, size: [96., 64.], spacing: 16., offset: [0., 0.] })),
            Op::Node(Node { id: 2, parent: 0, kind: 1, visible: true, z: 1., order: 1, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(2, Content::Graphics(vec![
                Draw { geometry: Geometry::Rect([8., 40., 32., 16.]), fill: 0x6080e0ff, stroke: 0x202020ff, stroke_width: 1.5 },
                Draw { geometry: Geometry::RoundRect([6., 6., 32., 24.], 6.), fill: 0xd06040ff, stroke: 0xffffffff, stroke_width: 2. },
                Draw { geometry: Geometry::Ellipse([64., 20., 14., 10.]), fill: 0x40a080c0, stroke: 0, stroke_width: 0. },
            ])),
            Op::Node(Node { id: 3, parent: 0, kind: 2, visible: true, z: 2., order: 2, transform: Transform([1., 0., 0., 1., 52., 34.]), alpha: 1., tint: u32::MAX }),
            Op::Content(3, Content::Image(Image {
                source_kind: 0, media: 0, source: hash, native: [4, 4], size: [24., 24.],
                crop: [0., 0., 1., 1.], flags: 0, lasso: None, adjust: None, radius: 4.,
            })),
            Op::Node(Node { id: 4, parent: 0, kind: 5, visible: true, z: 3., order: 3, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(4, Content::Particles(vec![Particle { rect: [82., 8., 6., 6.], color: 0xffe066ff }])),
        ];
        let mut scene = Scene::default(); scene.apply(frame).unwrap();

        gpu.set_text_mode(TextMode::Raster);
        let raster_img = gpu.export(&scene, &board).unwrap();
        gpu.set_text_mode(TextMode::Field);
        let field_img = gpu.export(&scene, &board).unwrap();
        assert_eq!(raster_img.rgba, field_img.rgba, "non-text frame must be byte-identical in Raster and Field modes");

        // Verify glyph page creation, born = -1, eviction immunity, and cleanup on mode switch.
        let mut text_frame = decode(&crate::protocol::packet(&[])).unwrap();
        text_frame.header.width = 64.; text_frame.header.height = 32.; text_frame.header.dpr = 1.; text_frame.header.clear = 0;
        text_frame.ops = vec![
            Op::Node(Node { id: 10, parent: 0, kind: 3, visible: true, z: 0., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(10, Content::Text(vec![TextRun {
                text: "Hi".into(), family: "Open Sans".into(), size: 16., weight: 400, italic: false,
                color: 0xffffffff, spacing: 0., x: 4., baseline: 20.,
            }])),
        ];
        let mut text_scene = Scene::default(); text_scene.apply(text_frame).unwrap();
        let _ = gpu.export(&text_scene, &Board::default()).unwrap();
        let page = gpu.textures.get("glyphs:0").expect("field mode created glyphs:0");
        assert_eq!(page.born, -1.0);
        gpu.set_texture_budget(64 * 1024 * 1024);
        assert!(gpu.textures.contains_key("glyphs:0"), "set_texture_budget must not evict glyph pages");
        gpu.set_text_mode(TextMode::Raster);
        assert!(!gpu.textures.keys().any(|k| k.starts_with("glyphs:")), "switching to Raster must free glyph pages");

        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn board_switch_evicts_previous_board_glyphs_before_allocating_past_cap() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let text_run = |s: &str| TextRun {
            text: s.into(), family: "Open Sans".into(), size: 16., weight: 400, italic: false,
            color: 0xffffffff, spacing: 0., x: 4., baseline: 20.,
        };
        // Seed 8 full pages (ATLAS_PAGES) owned by Board 1 text nodes 1..=8.
        let mut frame1 = decode(&crate::protocol::packet(&[])).unwrap();
        frame1.header.width = 128.; frame1.header.height = 64.; frame1.header.dpr = 1.;
        for i in 1..=8u32 {
            frame1.ops.push(Op::Node(Node { id: i, parent: 0, kind: 3, visible: true, z: 0., order: i, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }));
            frame1.ops.push(Op::Content(i, Content::Text(vec![text_run("A")])));
        }
        let mut scene = Scene::default();
        scene.apply(frame1).unwrap();
        let mut glyphs = Some(Glyphs::new(None));
        for i in 1..=8u32 {
            let rev = scene.nodes[&i].revision;
            glyphs.as_mut().unwrap().seed_live_node_cell(i, rev, ref_text::field::GlyphKey { face: u32::MAX, glyph: i }, PAGE, PAGE);
        }
        assert_eq!(glyphs.as_ref().unwrap().stats().pages, 8);

        // Node deletion (`Op::Remove`) + hidden node + board switch (`Op::Reset`) must prune dead
        // nodes and touch hidden nodes in `prepare_glyphs_for_rebuild` before `draw_order` inserts.
        let mut frame2 = decode(&crate::protocol::packet(&[])).unwrap();
        frame2.header.width = 128.; frame2.header.height = 64.; frame2.header.dpr = 1.;
        frame2.ops = vec![
            Op::Reset,
            Op::Node(Node { id: 20, parent: 0, kind: 3, visible: true, z: 0., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(20, Content::Text(vec![text_run("Board Two!")])),
            Op::Node(Node { id: 21, parent: 0, kind: 3, visible: false, z: 0., order: 1, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(21, Content::Text(vec![text_run("Hidden")])),
        ];
        scene.apply(frame2).unwrap();
        let mut seen_text = HashSet::new();
        prepare_glyphs_for_rebuild(&mut glyphs, &scene, &mut seen_text);
        assert!(seen_text.contains(&21), "hidden text node must be touched before visible inserts");
        let entry20 = &scene.nodes[&20];
        let Content::Text(runs20) = &entry20.content else { unreachable!() };
        glyphs.as_mut().unwrap().node(20, entry20.revision, runs20, 1., false);
        seen_text.insert(20);
        glyphs.as_mut().unwrap().end_rebuild(&seen_text);
        let stats = glyphs.as_ref().unwrap().stats();
        assert_eq!(stats.pages, 8, "board switch must reuse existing pages instead of allocating past cap");
        assert!(stats.evicted > 0, "dead Board 1 glyphs must be evicted during Board 2 rebuild");
    }

    #[test]
    fn settled_camera_only_zoom_retargets_the_emoji_strike() {
        crate::types::init_emoji_fixture();
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping emoji strike retarget: {error}"); return; }
        };
        gpu.set_text_mode(TextMode::Field);
        let mailbox = Arc::new(Mailbox::default());
        gpu.glyphs = Some(Glyphs::with_budget(Some(mailbox.clone()), Duration::MAX));
        let board = Board::default();
        let mut scene = Scene::default();
        // The camera is the group under the root whose transform changes (scene.rs); motion is read from it.
        let camera = |scale| Node {
            id: 1, parent: 100, kind: 0, visible: true, z: 0., order: 0,
            transform: Transform([scale, 0., 0., scale, 0., 0.]), alpha: 1., tint: u32::MAX,
        };
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.ops = vec![
            Op::Node(Node { id: 100, parent: 0, ..camera(1.) }),
            Op::Node(camera(0.999)),
            Op::Node(Node { id: 2, parent: 1, kind: 3, order: 1, ..camera(1.) }),
            Op::Content(2, Content::Text(vec![TextRun {
                text: "\u{e000}".into(), family: "MiRef Sbix Fixture".into(), size: 16.,
                weight: 400, italic: false, color: u32::MAX, spacing: 0., x: 0., baseline: 20.,
            }])),
        ];
        scene.apply(frame).unwrap();
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.ops = vec![Op::Node(camera(1.))];
        scene.apply(frame).unwrap();
        assert_eq!(scene.camera, Some(1));
        let revision = scene.content_revision;
        let take_strike = |gpu: &mut Gpu| {
            let uploads = gpu.glyphs.as_mut().unwrap().take_uploads();
            uploads.into_iter().find(|upload| upload.kind == PageKind::Bitmap)
                .map(|upload| (upload.width, upload.height))
        };
        gpu.update_media(&scene, &board, mailbox.clone());
        gpu.rebuild(&scene);
        assert_eq!(take_strike(&mut gpu), Some((4, 4)));
        let rebuilds = gpu.rebuilds;

        for (seq, scale) in [(2, 1.25), (3, 2.)] {
            let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
            frame.header.seq = seq;
            frame.ops = vec![Op::Node(camera(scale))];
            scene.apply(frame).unwrap();
            assert_eq!(scene.content_revision, revision);
            gpu.update_media(&scene, &board, mailbox.clone());
            gpu.rebuild(&scene);
            assert_eq!(gpu.rebuilds, rebuilds);
            assert!(take_strike(&mut gpu).is_none());
            gpu.camera_changed = Instant::now() - Duration::from_secs(1);
            assert!(gpu.update_media(&scene, &board, mailbox.clone()).0);
            gpu.rebuild(&scene);
            if scale == 1.25 {
                assert_eq!(gpu.rebuilds, rebuilds);
                assert!(take_strike(&mut gpu).is_none());
            } else {
                assert_eq!(gpu.rebuilds, rebuilds + 1);
                assert_eq!(take_strike(&mut gpu), Some((5, 3)));
            }
        }
    }
    #[test]
    fn add_font_triggers_rebuild_even_when_scene_revision_is_unchanged() {
        let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        let runs = [TextRun {
            text: "Hi".into(), family: "Open Sans".into(), size: 16., weight: 400, italic: false,
            color: 0xffffffff, spacing: 0., x: 4., baseline: 20.,
        }];
        glyphs.node(1, 1, &runs, 1., false);
        let cached_epoch = glyphs.epoch();
        assert!(!rebuild_needed(TextMode::Field, Some(glyphs.epoch()), cached_epoch, 1, 1, 1, 1, 1, 1));

        // Adding a font without mutating scene revisions must invalidate rebuild_needed AND make
        // receive() report a change so update_media bumps media_revision.
        ref_text::add_font(include_bytes!("../../ref-text/fonts/OpenSans-Light.ttf").to_vec());
        assert!(rebuild_needed(TextMode::Field, Some(glyphs.epoch()), cached_epoch, 1, 1, 1, 1, 1, 1));
        assert!(glyphs.receive(), "receive() must report font_epoch change");
        assert!(rebuild_needed(TextMode::Field, Some(glyphs.epoch()), cached_epoch, 1, 1, 1, 1, 1, 1));

        // When a GPU adapter is available, also verify the full Gpu::export + update_media path.
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        gpu.set_text_mode(TextMode::Field);
        let mut frame = decode(&crate::protocol::packet(&[])).unwrap();
        frame.header.width = 64.; frame.header.height = 32.; frame.header.dpr = 1.; frame.header.clear = 0;
        frame.ops = vec![
            Op::Node(Node { id: 1, parent: 0, kind: 3, visible: true, z: 0., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }),
            Op::Content(1, Content::Text(runs.to_vec())),
        ];
        let mut scene = Scene::default();
        scene.apply(frame).unwrap();
        let _ = gpu.export(&scene, &Board::default()).unwrap();
        assert_eq!(gpu.glyphs.as_ref().unwrap().builds(), 1);
        ref_text::add_font(include_bytes!("../../ref-text/fonts/OpenSans-Light.ttf").to_vec());
        let (changed, _) = gpu.update_media(&scene, &Board::default(), Arc::new(Mailbox::default()));
        assert!(changed);
        gpu.rebuild(&scene);
        assert_eq!(gpu.glyphs.as_ref().unwrap().builds(), 2);
    }
    #[test]
    fn raster_font_epoch_discards_cached_textures_and_requests_a_redraw() {
        let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        gpu.set_text_mode(TextMode::Raster);
        let scene = Scene::default();
        let board = Board::default();
        let mailbox = Arc::new(Mailbox::default());
        gpu.update_media(&scene, &board, mailbox.clone());

        let key = "text:1:1:0:rgba123456:1.000000".to_owned();
        gpu.upload(key.clone(), Pixels { width: 1, height: 1, bytes: vec![255; 4], mips: vec![] });
        gpu.text_rects.insert(key.clone(), TextTexture { rect: [0., 0., 1., 1.], rgb: Some([0x12, 0x34, 0x56]), whole: true });
        gpu.text_last.insert("text:1:1:0:".to_owned(), key.clone());

        ref_text::add_font(include_bytes!("../../ref-text/fonts/OpenSans-Light.ttf").to_vec());
        assert!(gpu.update_media(&scene, &board, mailbox).0);
        assert!(!gpu.textures.contains_key(&key));
        assert!(gpu.text_rects.is_empty());
        assert!(gpu.text_last.is_empty());
    }
    #[test]
    fn oom_fallback_latches_raster_mode_for_session() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU OOM latch test: {error}"); return; }
        };
        gpu.set_text_mode(TextMode::Field);
        assert_eq!(gpu.text_mode(), TextMode::Field);
        gpu.fallback_to_raster_on_oom();
        assert_eq!(gpu.text_mode(), TextMode::Raster);
        assert!(gpu.glyph_oom_logged);
        // Subsequent settings sync trying to re-enable Field mode must stay in Raster for the session.
        gpu.set_text_mode(TextMode::Field);
        assert_eq!(gpu.text_mode(), TextMode::Raster);
    }
    #[test]
    fn leaf_chrome_updates_refresh_pixels_without_rebuilding_world() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU leaf-chrome test: {error}"); return; }
        };
        gpu.set_text_mode(TextMode::Field);
        gpu.set_bounds(Bounds { width: 80., height: 40., dpr: 1. });
        let mut scene = Scene::default();
        let make_frame = |world_x: f64, sheet_x: f32, sheet_visible: bool, with_world_child: bool| {
            let mut f = decode(&crate::protocol::packet(&[])).unwrap();
            f.header.width = 80.; f.header.height = 40.; f.header.dpr = 1.; f.header.clear = 0;
            f.ops.push(Op::Node(Node { id: 1, parent: 0, kind: 0, visible: true, z: 0., order: 0,
                transform: Transform([1., 0., 0., 1., world_x, 0.]), alpha: 1., tint: u32::MAX }));
            f.ops.push(Op::Node(Node { id: 4, parent: 0, kind: 1, visible: sheet_visible, z: -2., order: 0,
                transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }));
            if sheet_visible {
                f.ops.push(Op::Content(4, Content::Graphics(vec![Draw {
                    geometry: Geometry::Rect([sheet_x, 4., 20., 20.]), fill: 0x2060e0ff, stroke: 0, stroke_width: 0.,
                }])));
            }
            f.ops.push(Op::Node(Node { id: 3, parent: 0, kind: 1, visible: false, z: 2., order: 0,
                transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }));
            if with_world_child {
                f.ops.push(Op::Node(Node { id: 16, parent: 1, kind: 3, visible: true, z: 0., order: 0,
                    transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }));
                f.ops.push(Op::Content(16, Content::Text(vec![TextRun {
                    text: "A".into(), family: "Open Sans".into(), size: 16., weight: 400, italic: false,
                    color: 0xffffffff, spacing: 0., x: 2., baseline: 34.,
                }])));
            }
            f
        };
        scene.apply(make_frame(0., 4., true, true)).unwrap();
        let img1 = gpu.read_pixels(&scene, 80, 40).unwrap();
        assert_eq!(gpu.rebuilds, 1);
        let px = |img: &RenderedImage, x: u32, y: u32| -> [u8; 4] {
            let i = (y * img.width + x) as usize * 4;
            [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
        };
        assert!(px(&img1, 14, 14)[2] > 180 && px(&img1, 14, 14)[3] == 255, "sheet at x=4..24");
        assert_eq!(px(&img1, 54, 14)[3], 0, "x=54 clear before move");

        // Camera move shifts WORLD and SHEET without triggering a full rebuild.
        scene.apply(make_frame(12., 44., true, false)).unwrap();
        let img2 = gpu.read_pixels(&scene, 80, 40).unwrap();
        assert_eq!(gpu.rebuilds, 1, "leaf-chrome update must not trigger c.rebuild");
        assert_eq!(px(&img2, 14, 14)[3], 0, "old sheet position cleared");
        assert!(px(&img2, 54, 14)[2] > 180 && px(&img2, 54, 14)[3] == 255, "new sheet position drawn");

        // Hiding SHEET clears its pixels without triggering a full rebuild.
        scene.apply(make_frame(24., 44., false, false)).unwrap();
        let img3 = gpu.read_pixels(&scene, 80, 40).unwrap();
        assert_eq!(gpu.rebuilds, 1, "hiding leaf chrome must not trigger c.rebuild");
        assert_eq!(px(&img3, 54, 14)[3], 0, "hidden sheet produces no pixels");
    }

    #[test]
    fn set_texture_budget_clamps_to_16_mib_floor_and_evicts() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU budget floor test: {error}"); return; }
        };
        gpu.set_texture_budget(1);
        assert_eq!(gpu.texture_budget, MIN_TEXTURE_BUDGET);
        assert_eq!(MIN_TEXTURE_BUDGET, 16 * 1024 * 1024);

        gpu.set_texture_budget(24 * 1024 * 1024);
        assert_eq!(gpu.texture_budget, 24 * 1024 * 1024);

        gpu.set_texture_budget(u64::MAX);
        assert_eq!(gpu.texture_budget, MAX_TEXTURE_BUDGET);

        // Upload three 8 MiB off-screen textures (24 MiB total) and shrink budget to 16 MiB.
        gpu.set_texture_budget(64 * 1024 * 1024);
        for i in 0..3u8 {
            let pixels = Pixels { width: 2048, height: 1024, bytes: vec![i; 2048 * 1024 * 4], mips: vec![] };
            gpu.upload(format!("offscreen:{i}"), pixels);
        }
        gpu.visible_keys.clear();
        assert!(gpu.stats().gpu_bytes >= 24 * 1024 * 1024);

        gpu.set_texture_budget(MIN_TEXTURE_BUDGET);
        assert_eq!(gpu.texture_budget, MIN_TEXTURE_BUDGET);
        assert!(gpu.stats().gpu_bytes <= MIN_TEXTURE_BUDGET, "off-screen textures must evict down to 16 MiB floor");
    }

    fn image_scene(source: &str, media: u8) -> Scene { image_scene_of(source, media, 0, [64., 64.]) }
    fn image_scene_of(source: &str, media: u8, flags: u8, size: [f64; 2]) -> Scene {
        let mut f = decode(&crate::protocol::packet(&[])).unwrap();
        f.header.width = size[0] as _;
        f.header.height = size[1] as _;
        f.header.dpr = 1.;
        f.header.clear = 0;
        f.ops = vec![
            Op::Node(Node {
                id: 1, parent: 0, kind: 2, visible: true, z: 0., order: 0,
                transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX,
            }),
            Op::Content(1, Content::Image(Image {
                source_kind: 0, media, source: source.into(), native: size.map(|v| v as _),
                size: size.map(|v| v as _), crop: [0., 0., 1., 1.], flags, lasso: None, adjust: None, radius: 0.,
            })),
        ];
        let mut scene = Scene::default();
        scene.apply(f).unwrap();
        scene
    }

    #[test]
    fn parked_image_is_reused_in_the_matching_boards_first_frame() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU texture reuse test: {error}"); return; }
        };
        let source = "a".repeat(64);
        let key = format!("{source}@4#0");
        let board = Board { root: "/a".into(), board: Some("board".into()), binding_gen: 1, ..Board::default() };
        gpu.set_bounds(Bounds { width: 128., height: 128., dpr: 1. });
        gpu.rebind(&board);
        gpu.upload(key.clone(), Pixels { width: 4, height: 4, bytes: vec![255; 64], mips: vec![] });
        gpu.native_sides.insert(source.clone(), 4);
        let bytes = gpu.stats().gpu_bytes;

        gpu.park(2);
        assert!(!gpu.textures.contains_key(&key));
        assert_eq!(gpu.stats().textures, 1);
        assert_eq!(gpu.stats().gpu_bytes, bytes);

        let other_root = Board { root: "/b".into(), binding_gen: 3, ..board.clone() };
        gpu.rebind(&other_root);
        assert!(!gpu.textures.contains_key(&key));

        let returned = Board { binding_gen: 4, ..board };
        gpu.rebind(&returned);
        gpu.update_media(&image_scene(&source, 0), &returned, Arc::new(Mailbox::default()));
        assert_eq!(gpu.image_keys.get(&1), Some(&key));
        assert_eq!(gpu.textures[&key].born, -1.);
        assert_eq!(gpu.stats().gpu_bytes, bytes);
    }

    #[test]
    fn a_cached_preview_is_drawn_until_an_evicted_texture_is_replaced() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let source = "a".repeat(64);
        let board = Board { binding_gen: 1, ..Board::default() };
        let mailbox = Arc::new(Mailbox::default());
        let mut scene = image_scene(&source, 0);
        let Content::Image(image) = &mut scene.nodes.get_mut(&1).unwrap().content else { unreachable!() };
        image.native = [128, 128];
        let key = format!("{source}@128#0");
        let preview = format!("preview:{source}");
        let pixels = || Pixels { width: 128, height: 128, bytes: vec![255; 128 * 128 * 4], mips: vec![] };

        gpu.set_bounds(Bounds { width: 128., height: 128., dpr: 2. });
        gpu.rebind(&board);
        gpu.cache_preview(&key, &pixels());
        // Force just enough eviction to remove the full texture while the image is off screen.
        gpu.upload(key.clone(), pixels());
        gpu.visible_keys.clear();
        gpu.trim_textures(None, gpu.texture_budget - gpu.textures[&preview].bytes - gpu.textures[""].bytes);
        assert!(!gpu.textures.contains_key(&key));

        gpu.update_media(&scene, &board, mailbox.clone());
        assert_eq!(gpu.image_keys[&1], preview);
        assert!(gpu.visible_keys.contains(&preview));

        gpu.upload(key.clone(), pixels());
        gpu.update_media(&scene, &board, mailbox);
        assert_eq!(gpu.image_keys[&1], key);
        assert_eq!(gpu.previous[&1].0, preview);
    }

    #[test]
    fn a_stand_in_stays_until_the_next_one_is_ready() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let original = "a".repeat(64);
        let blur = ref_pur::look::encode(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
        let (look, small) = (format!("look:{blur}~{original}"), format!("{}~{original}", "5".repeat(64)));
        let board = Board { binding_gen: 1, ..Board::default() };
        let mailbox = Arc::new(Mailbox::default());
        gpu.set_bounds(Bounds { width: 128., height: 128., dpr: 2. });
        gpu.rebind(&board);
        let pixels = || Pixels { width: 128, height: 128, bytes: vec![255; 128 * 128 * 4], mips: vec![] };
        let mut show = |gpu: &mut Gpu, source: &str| {
            let mut scene = image_scene(source, 0);
            let Content::Image(image) = &mut scene.nodes.get_mut(&1).unwrap().content else { unreachable!() };
            image.native = [128, 128];
            gpu.update_media(&scene, &board, mailbox.clone());
            gpu.image_keys.get(&1).cloned()
        };
        // The blur needs no file, and neither of the next two leaves the picture empty while it is read.
        let blurred = show(&mut gpu, &look);
        assert_eq!(blurred, Some(format!("{look}@32#0")));
        assert_eq!(show(&mut gpu, &small), blurred);
        let key = format!("{small}@128#0");
        gpu.upload(key.clone(), pixels());
        assert_eq!(show(&mut gpu, &small), Some(key.clone()));
        assert_eq!(gpu.previous[&1].0, blurred.unwrap(), "one fades into the other");
        assert_eq!(show(&mut gpu, &original), Some(key));
        let full = format!("{original}@128#0");
        gpu.upload(full.clone(), pixels());
        assert_eq!(show(&mut gpu, &original), Some(full));
        // Another picture in the same place starts empty.
        assert_eq!(show(&mut gpu, &"b".repeat(64)), None);
        assert_eq!(show(&mut gpu, "look:nonsense~c"), None);
    }

    #[test]
    fn parking_same_board_merges_new_textures() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let board = Board { root: "/library".into(), board: Some("a".into()), binding_gen: 1, ..Board::default() };
        gpu.rebind(&board);
        gpu.upload("first@4#0".into(), Pixels { width: 4, height: 4, bytes: vec![1; 64], mips: vec![] });
        gpu.park_current_board();
        gpu.board_key = Some((board.root.clone(), board.board.clone(), 2));
        gpu.upload("second@4#0".into(), Pixels { width: 4, height: 4, bytes: vec![2; 64], mips: vec![] });
        gpu.park_current_board();

        let cached = &gpu.parked_boards[0].1;
        assert!(cached.textures.contains_key("first@4#0"));
        assert!(cached.textures.contains_key("second@4#0"));
        assert_eq!(cached.bytes, 128);
    }

    #[test]
    fn direct_rebind_reuses_textures_across_boards_and_generations() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let a = Board { root: "/library".into(), board: Some("a".into()), binding_gen: 1, ..Board::default() };
        let b = Board { board: Some("b".into()), binding_gen: 2, ..a.clone() };
        let key = "a@4#0";
        gpu.rebind(&a);
        gpu.upload(key.into(), Pixels { width: 4, height: 4, bytes: vec![255; 64], mips: vec![] });
        gpu.native_sides.insert("a".into(), 4);

        gpu.rebind(&b);
        assert!(!gpu.textures.contains_key(key));
        assert_eq!(gpu.stats().textures, 1);

        let a = Board { binding_gen: 3, ..a };
        gpu.rebind(&a);
        assert!(gpu.textures.contains_key(key));
        assert_eq!(gpu.native_sides.get("a"), Some(&4));
        gpu.image_keys.insert(1, key.into());

        gpu.rebind(&Board { binding_gen: 4, ..a });
        assert_eq!(gpu.board_key.as_ref().unwrap().2, 4);
        assert_eq!(gpu.textures[key].born, -1.);
        assert_eq!(gpu.stats().textures, 1);
        assert!(gpu.parked_boards.is_empty());
        assert!(gpu.image_keys.is_empty());
    }

    #[test]
    fn park_releases_the_multisample_target() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        gpu.multisample_target = Some(gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: PATH_MSAA_SAMPLES,
            dimension: wgpu::TextureDimension::D2,
            format: gpu.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        }).create_view(&Default::default()));

        gpu.park(2);

        assert!(gpu.multisample_target.is_none());
    }

    #[test]
    fn parked_gif_restores_seek_with_frame_zero_missing() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let source = "a".repeat(64);
        let frame = format!("{source}@4#5");
        let board = Board { root: "/library".into(), board: Some("a".into()), binding_gen: 1, ..Board::default() };
        gpu.set_bounds(Bounds { width: 128., height: 128., dpr: 1. });
        gpu.rebind(&board);
        gpu.upload(frame.clone(), Pixels { width: 4, height: 4, bytes: vec![255; 64], mips: vec![] });
        gpu.textures.get_mut(&frame).unwrap().frame_count = 8;
        gpu.native_sides.insert(source.clone(), 4);
        gpu.park(2);

        let board = Board { binding_gen: 3, ..board };
        gpu.rebind(&board);
        gpu.set_media(vec![Media { id: "1".into(), playing: false, time: 5., seek: Some(5.),
            looping: false, muted: true, volume: 0., speed: 1. }]);
        gpu.update_media(&image_scene(&source, 1), &board, Arc::new(Mailbox::default()));
        assert_eq!(gpu.gifs[&1].index, 5);
        assert_eq!(gpu.image_keys.get(&1), Some(&frame));
    }

    fn budget_test_pixels() -> Pixels {
        Pixels { width: 1536, height: 1024, bytes: vec![0; 6 * 1024 * 1024], mips: vec![] }
    }

    #[test]
    fn texture_budget_partially_evicts_a_parked_board() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let a = Board { root: "/library".into(), board: Some("a".into()), binding_gen: 1, ..Board::default() };
        gpu.set_texture_budget(MIN_TEXTURE_BUDGET);
        gpu.rebind(&a);
        let now = Instant::now();
        for (source, age) in [("oldest", 2), ("older", 1), ("newest", 0)] {
            let key = format!("{source}@1536#0");
            gpu.upload(key.clone(), budget_test_pixels());
            gpu.textures.get_mut(&key).unwrap().touched = now - Duration::from_secs(age);
            gpu.native_sides.insert(source.into(), 1536);
        }
        assert!(gpu.stats().gpu_bytes > MIN_TEXTURE_BUDGET, "visible textures may go over budget");

        gpu.park(2);
        let cached = &gpu.parked_boards[0].1;
        assert_eq!(cached.textures.len(), 2);
        assert!(!cached.textures.contains_key("oldest@1536#0"));
        assert!(!cached.native_sides.contains_key("oldest"));

        gpu.rebind(&Board { board: Some("b".into()), binding_gen: 3, ..a.clone() });
        gpu.upload("b@1536#0".into(), budget_test_pixels());
        assert!(gpu.stats().gpu_bytes <= MIN_TEXTURE_BUDGET);
        gpu.rebind(&Board { binding_gen: 4, ..a });
        assert!(gpu.textures.contains_key("newest@1536#0"));
        assert!(!gpu.textures.contains_key("older@1536#0"));
        assert_eq!(gpu.native_sides, HashMap::from([("newest".into(), 1536)]));
    }

    #[test]
    fn texture_budget_evicts_stale_rasters_and_offscreen_textures_before_the_margin() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let a = Board { root: "/library".into(), board: Some("a".into()), binding_gen: 1, ..Board::default() };
        gpu.rebind(&a);
        gpu.upload("parked@1536#0".into(), budget_test_pixels());
        let parked_touched = gpu.textures["parked@1536#0"].touched;
        gpu.rebind(&Board { board: Some("b".into()), binding_gen: 2, ..a.clone() });
        for key in ["offscreen@1536#0", "near@1536#0", "text:stale"] {
            gpu.upload(key.into(), budget_test_pixels());
        }
        gpu.textures.get_mut("offscreen@1536#0").unwrap().touched = parked_touched - Duration::from_secs(1);
        gpu.textures.get_mut("near@1536#0").unwrap().touched = parked_touched - Duration::from_secs(2);
        gpu.textures.get_mut("text:stale").unwrap().touched = parked_touched + Duration::from_secs(1);
        gpu.visible_keys.remove("offscreen@1536#0");
        gpu.visible_keys.remove("near@1536#0");
        gpu.visible_keys.remove("text:stale");
        gpu.near_sources.insert("near".into());

        gpu.set_texture_budget(MIN_TEXTURE_BUDGET);
        assert!(!gpu.textures.contains_key("offscreen@1536#0"));
        assert!(!gpu.textures.contains_key("text:stale"));
        assert!(gpu.textures.contains_key("near@1536#0"));
        gpu.rebind(&Board { binding_gen: 3, ..a });
        assert!(gpu.textures.contains_key("parked@1536#0"));
    }

    #[test]
    fn texture_budget_evicts_the_least_recently_used_parked_texture() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU parked texture budget test: {error}"); return; }
        };
        let board = |id: &str, binding_gen| Board {
            root: "/a".into(), board: Some(id.into()), binding_gen, ..Board::default()
        };
        for (id, generation) in [("a", 1), ("b", 3)] {
            gpu.rebind(&board(id, generation));
            gpu.upload(format!("{id}@1536#0"), budget_test_pixels());
            gpu.park(generation + 1);
        }
        gpu.rebind(&board("a", 5));
        gpu.textures.get_mut("a@1536#0").unwrap().touched = Instant::now();
        gpu.park(6);
        gpu.rebind(&board("c", 7));
        gpu.upload("c@1536#0".into(), budget_test_pixels());
        gpu.set_texture_budget(MIN_TEXTURE_BUDGET);
        assert_eq!(gpu.stats().textures, 2);
        assert!(gpu.stats().gpu_bytes <= MIN_TEXTURE_BUDGET);

        gpu.park(8);
        gpu.rebind(&board("b", 9));
        assert!(!gpu.textures.contains_key("b@1536#0"));
        gpu.rebind(&board("a", 10));
        assert!(gpu.textures.contains_key("a@1536#0"), "revisiting A made it more recent than B");
        gpu.textures.get_mut("a@1536#0").unwrap().touched = Instant::now();

        gpu.park(11);
        gpu.rebind(&board("b", 12));
        gpu.upload("b@1536#0".into(), budget_test_pixels());
        assert_eq!(gpu.stats().textures, 2);
        assert!(gpu.stats().gpu_bytes <= MIN_TEXTURE_BUDGET);
        gpu.rebind(&board("c", 13));
        assert!(!gpu.textures.contains_key("c@1536#0"), "new uploads also evict parked boards");
    }

    #[test]
    fn gpu_park_and_rebind_discard_stale_decodes_and_keep_exports_independent() {
        use std::sync::{Condvar, Mutex};

        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU park/rebind test: {error}"); return; }
        };
        gpu.set_bounds(Bounds { width: 128., height: 128., dpr: 1. });

        // Create a temporary blob file on disk so Gpu::blob() resolves it for both live decode and export.
        let root = std::env::temp_dir().join(format!("ref-canvas-rebind-drain-{}", std::process::id()));
        let blobs = root.join("_blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        let hash = "b".repeat(64);
        // Valid 1x1 opaque green PNG for independent export verification.
        let png: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1,
            0, 0, 0, 1, 8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65,
            84, 120, 156, 99, 96, 248, 207, 240, 31, 0, 4, 1, 1, 255, 113, 235, 71,
            229, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        std::fs::write(blobs.join(&hash), png).unwrap();

        #[derive(Default)]
        struct Gate {
            a_started: bool,
            release_a: bool,
            probe_started: bool,
        }
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let decoder_gate = gate.clone();
        let shared = media::SharedPool::with_decoder(
            1,
            media::DECODE_BUDGET,
            Arc::new(move |req: &Request| {
                let (lock, cv) = &*decoder_gate;
                let mut g = lock.lock().unwrap();
                if req.binding_gen == 1 {
                    g.a_started = true;
                    cv.notify_all();
                    if !cv.wait_timeout_while(g, Duration::from_secs(10), |g| !g.release_a).unwrap().0.release_a {
                        return Err("test did not release the decoder".into());
                    }
                    return Ok((Pixels { width: 2, height: 2, bytes: vec![0xAA; 16], mips: vec![] }, 1, 0.1));
                }
                g.probe_started = true;
                cv.notify_all();
                Err("probe has no pixels".into())
            }),
        );

        let mailbox = Arc::new(Mailbox::default());
        gpu.pool = Some(Pool::from_shared(shared, gpu.renderer_id, mailbox.clone(), 1));

        let scene_a = image_scene(&hash, 0);
        let board_a = Board { root: root.clone(), board: Some("same-board".into()), active: Some("same-board".into()), binding_gen: 1, ..Board::default() };

        // The render loop binds the new board first, then applies its media commands, then updates
        // media: commands queued for the new binding must survive that tick instead of being wiped.
        gpu.rebind(&board_a);
        gpu.upload("stale:a@64#0".into(), Pixels { width: 4, height: 4, bytes: vec![255; 64], mips: vec![] });
        gpu.set_media(vec![Media {
            id: "1".into(), playing: true, time: 1.5, seek: None,
            looping: true, muted: true, volume: 0., speed: 1.,
        }]);
        let (_, progress_a) = gpu.update_media(&scene_a, &board_a, mailbox.clone());
        assert_eq!(progress_a.len(), 1);
        assert_eq!(progress_a[0].binding_gen, 1);
        assert_eq!(gpu.board_key, Some((root.clone(), Some("same-board".into()), 1)));

        // Wait deterministically for Board A's decode to enter the worker.
        {
            let (lock, cv) = &*gate;
            let g = lock.lock().unwrap();
            assert!(cv.wait_timeout_while(g, Duration::from_secs(10), |g| !g.a_started).unwrap().0.a_started);
        }

        // Return to the same board under a fresh binding while its original decode is in flight.
        gpu.park(2);
        let returned = Board { binding_gen: 3, ..board_a.clone() };
        gpu.rebind(&returned);
        assert_eq!(gpu.board_key, Some((root.clone(), Some("same-board".into()), 3)));
        assert_eq!(gpu.stats().textures, 1, "the already-uploaded texture survives");
        assert_eq!(gpu.stats().decode_queue, 0, "rebind must drain Board A decode queue");
        assert!(gpu.media.is_empty(), "rebind must drain Board A media commands");
        assert!(gpu.blob_paths.is_empty());

        // The sole worker must process the stale completion before it can start this probe.
        gpu.pool.as_ref().unwrap().schedule(3, vec![Request {
            renderer_id: gpu.renderer_id, binding_gen: 3, key: "probe".into(),
            path: blobs.join(&hash), side: 1, frame: 0, video: false, cost: 4,
        }]);
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            g.release_a = true;
            cv.notify_all();
            assert!(cv.wait_timeout_while(g, Duration::from_secs(10), |g| !g.probe_started).unwrap().0.probe_started);
        }

        // The fresh binding accepts playback commands without uploading the old decode.
        let empty_scene = Scene::default();
        gpu.set_media(vec![Media {
            id: "2".into(), playing: false, time: 3.0, seek: None,
            looping: false, muted: true, volume: 0., speed: 1.,
        }]);
        let (_, progress_b) = gpu.update_media(&empty_scene, &returned, mailbox.clone());
        assert_eq!(gpu.stats().textures, 1, "stale Board A decode must not upload after rebind");
        assert_eq!(progress_b.len(), 1);
        assert_eq!(progress_b[0].id, "2");
        assert_eq!(progress_b[0].binding_gen, 3);

        // Suspend must drain all textures (including glyph pages), media, batches and decodes.
        gpu.upload("live:b@64#0".into(), Pixels { width: 4, height: 4, bytes: vec![255; 64], mips: vec![] });
        gpu.upload("glyphs:0".into(), Pixels { width: 4, height: 4, bytes: vec![255; 64], mips: vec![] });
        assert_eq!(gpu.stats().textures, 3);
        gpu.park(4);
        assert_eq!(gpu.parked_boards.len(), 1);
        gpu.suspend(5);
        assert_eq!(gpu.stats().textures, 0, "suspend must drain all textures including glyph pages");
        assert_eq!(gpu.stats().decode_queue, 0);
        assert!(gpu.media.is_empty());
        assert!(gpu.batches.is_empty());
        assert!(!gpu.busy());
        assert!(!gpu.animating());

        // The noop backend exercises cache bookkeeping but cannot render export pixels.
        let mut offscreen = Gpu::new(None).unwrap();
        if offscreen.device.adapter_info().backend != wgpu::Backend::Noop {
            let exported = offscreen.export(&scene_a, &board_a).unwrap();
            assert_eq!((exported.width, exported.height), (64, 64));
            assert!(exported.rgba[1] >= 250 && exported.rgba[3] == 255, "independent export rendered Board A blob");
        }

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_frameless_tick_keeps_the_last_opaque_backdrop() {
        // A rebind wakes the render thread before the incoming tab's frame is queued, so its first
        // tick draws an empty scene: that tick must never present a transparent hole or black flash.
        let app_background = color(DEFAULT_BACKDROP, 1., u32::MAX);
        assert_eq!(DEFAULT_BACKDROP, 0x181c_22ff);

        let mut last = app_background;
        assert_eq!(backdrop(None, &mut last), (app_background, true), "the default backdrop is opaque");

        // A board frame sets the backdrop and is opaque.
        let mut header = Header { seq: 1, width: 100., height: 80., dpr: 1., flags: 0, clear: 0xffff_ffff };
        let board_white = color(0xffff_ffff, 1., u32::MAX);
        assert_eq!(backdrop(Some(&header), &mut last), (board_white, true));
        assert_eq!(backdrop(None, &mut last), (board_white, true), "a frameless tick keeps the board's colour");

        // An overlay/clear frame is explicitly transparent and must not replace the retained backdrop.
        header.flags = 4;
        assert_eq!(backdrop(Some(&header), &mut last), ([0.; 4], false));
        assert_eq!(backdrop(None, &mut last), (board_white, true), "overlay frames keep the backdrop");
    }

    #[test]
    fn purge_images_drops_textures_but_keeps_media_and_the_binding() {
        let mut gpu = match Gpu::new(None) {
            Ok(gpu) => gpu,
            Err(error) => { eprintln!("Skipping GPU purge test: {error}"); return; }
        };
        let mailbox = Arc::new(Mailbox::default());
        let shared = media::SharedPool::with_decoder(1, media::DECODE_BUDGET, Arc::new(|_: &Request| {
            Ok((Pixels { width: 1, height: 1, bytes: vec![0x33; 4], mips: Vec::new() }, 1, 0.1))
        }));
        let generation = 3;
        gpu.pool = Some(Pool::from_shared(shared, gpu.renderer_id, mailbox, generation));
        gpu.rebind(&Board { root: "/root".into(), board: Some("board".into()), active: None, binding_gen: generation, ..Board::default() });
        gpu.set_media(vec![Media { id: "1".into(), playing: true, time: 1.5, seek: None, looping: true, muted: true, volume: 0., speed: 1. }]);
        gpu.media_last.insert(1, (true, 1.5, 10.0, Instant::now()));
        gpu.upload("img:gif@64#0".into(), Pixels { width: 2, height: 2, bytes: vec![9; 16], mips: vec![] });
        assert_eq!(gpu.stats().textures, 1);

        gpu.purge_images();

        assert_eq!(gpu.stats().textures, 0, "cached image textures must be released");
        assert_eq!(gpu.image_revision, u64::MAX, "the next tick must re-request the visible images");
        assert!(gpu.board_key.is_some(), "a purge is not a board switch: the binding must survive");
        assert!(gpu.media.contains_key(&1), "playback commands must survive, or GIFs and videos stop");
        assert_eq!(gpu.media_last.len(), 1, "playback state must survive a purge");
        // The next tick uploads the visible images again rather than treating the board as new.
        gpu.update_media(&Scene::default(), &Board { root: "/root".into(), board: Some("board".into()), active: None, binding_gen: generation, ..Board::default() },
            Arc::new(Mailbox::default()));
        assert!(gpu.board_key.is_some());
        assert_eq!(gpu.media.len(), 1);
    }

    #[test]
    fn a_surface_renderer_registers_its_decode_pool_before_the_host_can_rebind() {
        // The pool used to be created lazily on the render thread inside `update_media`, so a
        // `rebind`/`suspend` from the UI thread arrived while the pool did not know the renderer
        // yet and was dropped, letting stale decodes from the old board through.
        let renderer_id = media::next_renderer_id();
        let Ok(gpu) = Gpu::new_for_renderer(None, renderer_id, Some(Arc::new(Mailbox::default()))) else {
            eprintln!("Skipping GPU pool registration test: no GPU device");
            return;
        };
        let pool = gpu.pool.as_ref().expect("a renderer with a mailbox owns its pool from construction");
        assert_eq!(pool.shared_arc().binding_gen_of(renderer_id), Some(0), "registered before the first tick");
        media::rebind_renderer(renderer_id, 4);
        assert_eq!(pool.shared_arc().binding_gen_of(renderer_id), Some(4), "the render thread never ran update_media yet");

        // Offscreen exports keep their own synchronous cache: no shared client.
        let Ok(offscreen) = Gpu::new(None) else { return; };
        assert!(offscreen.pool.is_none());
    }

    #[test]
    fn screen_color_profile_selects_expected_surface_color_space_and_marks_dirty() {
        let both = wgpu::SurfaceColorSpaces::SRGB | wgpu::SurfaceColorSpaces::DISPLAY_P3;
        assert_eq!(choose_surface_color_space(false, both), wgpu::SurfaceColorSpace::Srgb);
        assert_eq!(choose_surface_color_space(true, both), wgpu::SurfaceColorSpace::DisplayP3);
        // DXGI / Linux surfaces that only advertise sRGB fall back cleanly without panicking.
        assert_eq!(
            choose_surface_color_space(true, wgpu::SurfaceColorSpaces::SRGB),
            wgpu::SurfaceColorSpace::Srgb
        );
        assert_eq!(
            choose_surface_color_space(true, wgpu::SurfaceColorSpaces::empty()),
            wgpu::SurfaceColorSpace::Auto
        );

        let Ok(mut gpu) = Gpu::new(None) else { return; };
        gpu.supported_color_spaces = both;
        gpu.cached_revision = 42;
        assert!(!gpu.screen_color_profile());
        assert!(gpu.set_screen_color_profile(true));
        assert!(gpu.screen_color_profile());
        assert_eq!(gpu.config.color_space, wgpu::SurfaceColorSpace::DisplayP3);
        assert_eq!(gpu.cached_revision, u64::MAX);
        assert!(!gpu.set_screen_color_profile(true), "no-op toggle returns false");
        assert!(gpu.set_screen_color_profile(false));
        assert!(!gpu.screen_color_profile());
    }

    #[test]
    fn legacy_desktop_modes_keep_the_memory_budget_and_parked_textures() {
        let Ok(mut gpu) = Gpu::new(None) else { return; };
        let board = Board { root: "/library".into(), board: Some("a".into()), binding_gen: 1, ..Board::default() };
        gpu.rebind(&board);
        gpu.set_texture_budget(64 * 1024 * 1024);
        let key = "offscreen@4#0";
        gpu.upload(key.into(), Pixels { width: 4, height: 4, bytes: vec![2; 64], mips: vec![] });
        gpu.textures.get_mut(key).unwrap().bytes = 48 * 1024 * 1024;
        gpu.visible_keys.clear();
        for legacy in [PerfMode::Disk, PerfMode::NoCache] {
            assert!(gpu.set_performance_mode(PerfMode::LowZoom));
            assert_eq!(gpu.performance_mode(), PerfMode::LowZoom);
            assert!(gpu.set_performance_mode(legacy));
            assert_eq!(gpu.performance_mode(), PerfMode::Memory);
            gpu.trim_textures(None, 0);
            assert!(gpu.textures.contains_key(key));
        }
        gpu.park(2);
        assert!(gpu.parked_boards[0].1.textures.contains_key(key));
    }

    /// The render loop on a real GIF file and the real displays: `MIREF_GIF=<file>`, `MIREF_DISPLAYS=<id>,<id>`.
    #[test]
    #[ignore = "Measures against real displays for some seconds"]
    fn a_gif_keeps_the_beat_of_each_display() {
        let file = std::env::var("MIREF_GIF").expect("MIREF_GIF");
        let root = std::env::temp_dir().join(format!("ref-canvas-gif-beat-{}", std::process::id()));
        let hash = "e".repeat(64);
        let blobs = root.join("bd").join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::copy(file, blobs.join(&hash)).unwrap();
        for display in std::env::var("MIREF_DISPLAYS").unwrap_or("0".into()).split(',').map(|id| id.parse::<u32>().unwrap()) {
            for follow in [false, true] {
                let mut gpu = Gpu::new(None).expect("GPU device");
                let board = Board { root: root.clone(), board: Some("bd".into()), active: Some("bd".into()), binding_gen: 1, ..Board::default() };
                let scene = image_scene_of(&hash, 1, 4, [900., 700.]);
                gpu.set_bounds(Bounds { width: 900., height: 700., dpr: 2. });
                gpu.rebind(&board);
                gpu.set_media(vec![Media { id: "1".into(), playing: true, time: 0., seek: None, looping: true, muted: true, volume: 0., speed: 1. }]);
                let mailbox = Arc::new(Mailbox::default());
                let mut watch = crate::beat::Follower::default();
                watch.follow(true, display);
                let (mut index, mut shown) = (0, Vec::new());
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(5) {
                    gpu.follow_display(follow, display);
                    let _ = mailbox.receive(Some(gpu.nap()));
                    gpu.update_media(&scene, &board, mailbox.clone());
                    let Some(gif) = gpu.gifs.get(&1) else { continue };
                    if gif.index != index && start.elapsed() > Duration::from_secs(1) {
                        // The refresh it appears on, at this display.
                        if let Some(beat) = watch.beat() { shown.push((beat.next(Instant::now()), beat.period)); }
                    }
                    index = gif.index;
                }
                let mut gaps = std::collections::BTreeMap::new();
                for pair in shown.windows(2) {
                    let refreshes = ((pair[1].0 - pair[0].0).as_secs_f64() / pair[1].1.as_secs_f64()).round() as u32;
                    *gaps.entry(refreshes).or_insert(0) += 1;
                }
                println!("display {display}, {:.1} Hz, beat {follow}: {:.1} frames/s, refreshes between frames {gaps:?}",
                    shown.last().map_or(0., |s| 1. / s.1.as_secs_f64()), shown.len() as f64 / 4.);
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gif_frame_step_and_extract_media_frame_readback_return_exact_frame_pngs() {
        // Minimal valid 2-frame 2x1 GIF89a: frame 0 = red (#ff0000), frame 1 = blue (#0000ff).
        let gif_bytes: &[u8] = &[
            b'G', b'I', b'F', b'8', b'9', b'a',
            2, 0, 1, 0, 0x80, 0, 0,
            255, 0, 0, 0, 0, 255,
            0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
            0x03, 0x01, 0x00, 0x00, 0x00,
            // Frame 0 (red)
            0x21, 0xF9, 0x04, 0x04, 10, 0, 0, 0,
            0x2C, 0, 0, 0, 0, 2, 0, 1, 0, 0,
            0x02, 0x02, 0x04, 0x0A, 0x00,
            // Frame 1 (blue)
            0x21, 0xF9, 0x04, 0x04, 10, 0, 0, 0,
            0x2C, 0, 0, 0, 0, 2, 0, 1, 0, 0,
            0x02, 0x02, 0x4C, 0x0A, 0x00,
            0x3B,
        ];
        let root = std::env::temp_dir().join(format!("ref-canvas-frame-step-{}", std::process::id()));
        let hash = "c".repeat(64);
        let blobs = root.join("bd").join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(&hash), gif_bytes).unwrap();

        let Ok(mut gpu) = Gpu::new(None) else {
            let _ = std::fs::remove_dir_all(&root);
            return;
        };
        let board = Board { root: root.clone(), board: Some("bd".into()), active: Some("bd".into()), binding_gen: 1, ..Board::default() };
        let scene = image_scene(&hash, 1);
        gpu.set_bounds(Bounds { width: 128., height: 128., dpr: 1. });
        gpu.rebind(&board);

        // Step to frame 1 BEFORE frame count is known from decode: index 1 must NOT be clamped to 0.
        gpu.set_media(vec![Media {
            id: "1".into(), playing: false, time: 1., seek: Some(1.),
            looping: true, muted: true, volume: 0., speed: 1.,
        }]);
        let (_, progress1) = gpu.update_media(&scene, &board, Arc::new(Mailbox::default()));
        assert_eq!(gpu.gifs[&1].index, 1, "paused frame step must preserve target frame index");
        assert!(progress1.iter().any(|p| p.id == "1" && (p.time - 1.0).abs() < 1e-4));

        // Extract frame 1 -> must decode as a valid 2x1 blue PNG.
        let png1 = gpu.extract_media_frame(&scene, &board, "1").expect("extract frame 1 png");
        let img1 = image::load_from_memory_with_format(&png1, image::ImageFormat::Png).unwrap().into_rgba8();
        assert_eq!(img1.dimensions(), (2, 1));
        let p1 = img1.get_pixel(0, 0).0;
        assert!(p1[2] > 200 && p1[0] < 40 && p1[3] == 255, "frame 1 should be blue, got {p1:?}");

        // Step back to frame 0 -> must extract a valid 2x1 red PNG.
        gpu.set_media(vec![Media {
            id: "1".into(), playing: false, time: 0., seek: Some(0.),
            looping: true, muted: true, volume: 0., speed: 1.,
        }]);
        let (_, _) = gpu.update_media(&scene, &board, Arc::new(Mailbox::default()));
        assert_eq!(gpu.gifs[&1].index, 0);
        let png0 = gpu.extract_media_frame(&scene, &board, "1").expect("extract frame 0 png");
        let img0 = image::load_from_memory_with_format(&png0, image::ImageFormat::Png).unwrap().into_rgba8();
        let p0 = img0.get_pixel(0, 0).0;
        assert!(p0[0] > 200 && p0[2] < 40 && p0[3] == 255, "frame 0 should be red, got {p0:?}");

        // Also verify GPU texture readback for an uploaded live video frame (BGRA green -> RGBA green PNG).
        let video_scene = image_scene(&hash, 2);
        gpu.upload("video:1".into(), Pixels {
            width: 2, height: 2,
            bytes: [0u8, 220, 10, 255].repeat(4),
            mips: Vec::new(),
        });
        let video_png = gpu.extract_media_frame(&video_scene, &board, "1").expect("extract live video texture png");
        let vimg = image::load_from_memory_with_format(&video_png, image::ImageFormat::Png).unwrap().into_rgba8();
        assert_eq!(vimg.dimensions(), (2, 2));
        let vp = vimg.get_pixel(0, 0).0;
        assert!(vp[1] > 180 && vp[0] < 40 && vp[2] < 40 && vp[3] == 255, "video readback should be green, got {vp:?}");

        let _ = std::fs::remove_dir_all(&root);
    }
}

fn rebuild_needed(
    text_mode: TextMode,
    glyph_epoch: Option<u64>,
    cached_glyph_epoch: u64,
    revision: u64,
    cached_revision: u64,
    structure: u64,
    cached_structure: u64,
    media: u64,
    cached_media: u64,
) -> bool {
    let glyph_epoch_stale = text_mode == TextMode::Field
        && glyph_epoch.is_some_and(|e| e != cached_glyph_epoch);
    glyph_epoch_stale
        || cached_revision != revision
        || cached_structure != structure
        || cached_media != media
}

fn prepare_glyphs_for_rebuild(glyphs: &mut Option<Glyphs>, scene: &Scene, seen_text: &mut HashSet<u32>) {
    if let Some(glyphs) = glyphs.as_mut() {
        glyphs.begin_rebuild(|id, rev| {
            scene.nodes.get(&id).is_some_and(|e| matches!(e.content, Content::Text(_)) && e.revision == rev)
        });
    }
    for (&id, entry) in &scene.nodes {
        if let Content::Text(runs) = &entry.content {
            if scene.world(id).is_none_or(|(_, alpha, _)| alpha == 0.) {
                let glyphs = glyphs.get_or_insert_with(|| Glyphs::new(None));
                glyphs.touch(id, entry.revision, runs);
                seen_text.insert(id);
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum TextPick { Exact(String), Older(String), Raster, Later }
/// Which texture a text run draws: the raster at this exact scale when cached, else its older raster once
/// `past_deadline` (the camera moves, or the frame's budget is spent). A run with no raster at all rasters
/// now unless `over_budget`; then it waits for a later frame.
fn pick_text(exact: Option<String>, older: Option<String>, past_deadline: bool, over_budget: bool) -> TextPick {
    match (exact, older) {
        (Some(key), _) => TextPick::Exact(key),
        (None, Some(key)) if past_deadline => TextPick::Older(key),
        (None, None) if over_budget => TextPick::Later,
        _ => TextPick::Raster,
    }
}

/// What makes text look out of date: the camera's transform and the window's size and pixel density.
#[derive(Clone, Copy, Default, PartialEq)]
struct View { camera: Option<Transform>, bounds: [f64; 3] }
impl View {
    fn of(scene: &Scene, bounds: Bounds) -> Self {
        // Nested worlds have an explicit batch camera. The desktop world is itself a root group.
        let camera = scene.camera.and_then(|id| scene.nodes.get(&id)).or_else(|| {
            scene.roots().iter().filter_map(|id| scene.nodes.get(id)).find(|entry| entry.node.kind == 0)
        }).map(|entry| entry.node.transform);
        Self { camera, bounds: [bounds.width, bounds.height, bounds.dpr] }
    }
}

/// Text rastering allowed per still frame; the rest keeps its old raster until the next frame.
const TEXT_RASTER_BUDGET: Duration = Duration::from_millis(4);
static PRESENT_GAP: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
