//! Interactive screen region capture overlay for Windows.
//!
//! Captures the full virtual screen (all monitors, Per-Monitor V2 physical pixels) into a
//! 32-bit top-down DIB via GDI `BitBlt`, displays a borderless topmost fullscreen overlay with a
//! dimmed backdrop and bright rubber-band selection rectangle, and encodes the selected crop to PNG.
use std::ffi::c_void;
use std::sync::Once;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleDC,
    CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
    ExcludeClipRect, FillRect, GetDC, HBITMAP, HBRUSH, HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT,
    ReleaseDC, RestoreDC, SRCCOPY, SaveDC, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, IDC_CROSS, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetForegroundWindow, SetWindowLongPtrW, TranslateMessage, WM_CAPTURECHANGED, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE,
    WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};

static REGISTER_OVERLAY_CLASS: Once = Once::new();

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ReleaseDC(std::ptr::null_mut(), self.0) };
        }
    }
}

struct DibSurface {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn create(screen_dc: HDC, width: i32, height: i32) -> Result<Self, String> {
        let dc = unsafe { CreateCompatibleDC(screen_dc) };
        if dc.is_null() {
            return Err(ref_core::i18n::tr("Could not create compatible device context for screen capture.").into_owned());
        }
        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // Top-down DIB so row 0 is the top edge.
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut raw_bits: *mut c_void = std::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut raw_bits, std::ptr::null_mut(), 0)
        };
        if bitmap.is_null() || raw_bits.is_null() {
            unsafe {
                if !bitmap.is_null() {
                    DeleteObject(bitmap as HGDIOBJ);
                }
                DeleteDC(dc);
            }
            return Err(ref_core::i18n::tr("Could not allocate bitmap for screen capture.").into_owned());
        }
        let old_bitmap = unsafe { SelectObject(dc, bitmap as HGDIOBJ) };
        Ok(Self { dc, bitmap, old_bitmap, bits: raw_bits as *mut u8, width, height })
    }

    fn byte_len(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 4
    }

    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.byte_len()) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len()) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                if !self.old_bitmap.is_null() {
                    SelectObject(self.dc, self.old_bitmap);
                }
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap as HGDIOBJ);
            }
        }
    }
}

struct SolidBrush(HBRUSH);
impl SolidBrush {
    fn new(r: u8, g: u8, b: u8) -> Self {
        let colorref = u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16);
        Self(unsafe { CreateSolidBrush(colorref) })
    }
}
impl Drop for SolidBrush {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteObject(self.0 as HGDIOBJ) };
        }
    }
}

struct OverlayState {
    orig_dc: HDC,
    dim_dc: HDC,
    border_outer: HBRUSH,
    border_inner: HBRUSH,
    width: i32,
    height: i32,
    dragging: bool,
    start: (i32, i32),
    current: (i32, i32),
    selected: Option<(i32, i32, i32, i32)>,
}

impl OverlayState {
    fn active_rect(&self) -> Option<(i32, i32, i32, i32)> {
        if !self.dragging {
            return None;
        }
        let x0 = self.start.0.min(self.current.0).clamp(0, self.width);
        let y0 = self.start.1.min(self.current.1).clamp(0, self.height);
        let x1 = self.start.0.max(self.current.0).clamp(0, self.width);
        let y1 = self.start.1.max(self.current.1).clamp(0, self.height);
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
    }

    fn clamp_point(&self, lparam: LPARAM) -> (i32, i32) {
        let x = ((lparam & 0xFFFF) as u16 as i16) as i32;
        let y = (((lparam >> 16) & 0xFFFF) as u16 as i16) as i32;
        (x.clamp(0, self.width), y.clamp(0, self.height))
    }
}

unsafe fn draw_rect_border(hdc: HDC, x0: i32, y0: i32, x1: i32, y1: i32, t: i32, brush: HBRUSH) {
    if brush.is_null() || x1 <= x0 || y1 <= y0 {
        return;
    }
    let edges = [
        RECT { left: x0, top: y0, right: x1, bottom: (y0 + t).min(y1) },
        RECT { left: x0, top: (y1 - t).max(y0), right: x1, bottom: y1 },
        RECT { left: x0, top: y0, right: (x0 + t).min(x1), bottom: y1 },
        RECT { left: (x1 - t).max(x0), top: y0, right: x1, bottom: y1 },
    ];
    for rc in &edges {
        unsafe { FillRect(hdc, rc, brush) };
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut OverlayState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };
    match msg {
        WM_ERASEBKGND => 1,
        WM_KEYDOWN => {
            if wparam == VK_ESCAPE as usize {
                state.selected = None;
                state.dragging = false;
                unsafe {
                    ReleaseCapture();
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_RBUTTONDOWN => {
            state.selected = None;
            state.dragging = false;
            unsafe {
                ReleaseCapture();
                DestroyWindow(hwnd);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let pt = state.clamp_point(lparam);
            state.start = pt;
            state.current = pt;
            state.dragging = true;
            unsafe {
                SetCapture(hwnd);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_MOUSEMOVE => {
            if state.dragging {
                state.current = state.clamp_point(lparam);
                unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            }
            0
        }
        WM_LBUTTONUP => {
            if state.dragging {
                state.current = state.clamp_point(lparam);
                let rect = state.active_rect();
                state.dragging = false;
                unsafe { ReleaseCapture() };
                if let Some((x0, y0, x1, y1)) = rect
                    && (x1 - x0) >= 2
                    && (y1 - y0) >= 2
                {
                    state.selected = Some((x0, y0, x1, y1));
                }
                unsafe { DestroyWindow(hwnd) };
            }
            0
        }
        WM_CAPTURECHANGED => {
            if state.dragging {
                state.dragging = false;
                unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_null() {
                let rc = ps.rcPaint;
                let pw = rc.right - rc.left;
                let ph = rc.bottom - rc.top;
                if let Some((x0, y0, x1, y1)) = state.active_rect() {
                    let saved = unsafe { SaveDC(hdc) };
                    unsafe {
                        ExcludeClipRect(hdc, x0, y0, x1, y1);
                        BitBlt(hdc, rc.left, rc.top, pw, ph, state.dim_dc, rc.left, rc.top, SRCCOPY);
                        RestoreDC(hdc, saved);
                        BitBlt(hdc, x0, y0, x1 - x0, y1 - y0, state.orig_dc, x0, y0, SRCCOPY);
                        draw_rect_border(hdc, x0, y0, x1, y1, 1, state.border_outer);
                        if x1 - x0 > 2 && y1 - y0 > 2 {
                            draw_rect_border(hdc, x0 + 1, y0 + 1, x1 - 1, y1 - 1, 1, state.border_inner);
                        }
                    }
                } else {
                    unsafe {
                        BitBlt(hdc, rc.left, rc.top, pw, ph, state.dim_dc, rc.left, rc.top, SRCCOPY);
                    }
                }
                unsafe { EndPaint(hwnd, &ps) };
            }
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Capture an interactive screen region across the Windows virtual screen and encode it as PNG.
pub fn capture_screen_region() -> Result<Option<Vec<u8>>, String> {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    if vw <= 0 || vh <= 0 {
        return Err(ref_core::i18n::tr("Could not determine screen dimensions.").into_owned());
    }

    let screen_dc = ScreenDc(unsafe { GetDC(std::ptr::null_mut()) });
    if screen_dc.0.is_null() {
        return Err(ref_core::i18n::tr("Could not acquire screen device context.").into_owned());
    }
    let orig = DibSurface::create(screen_dc.0, vw, vh)?;
    let blt_ok = unsafe { BitBlt(orig.dc, 0, 0, vw, vh, screen_dc.0, vx, vy, SRCCOPY | CAPTUREBLT) };
    if blt_ok == 0 {
        return Err(ref_core::i18n::tr("Could not capture the screen image.").into_owned());
    }

    let mut dim = DibSurface::create(screen_dc.0, vw, vh)?;
    for (dst, src) in dim.as_mut_slice().chunks_exact_mut(4).zip(orig.as_slice().chunks_exact(4)) {
        dst[0] = ((u16::from(src[0]) * 140) >> 8) as u8;
        dst[1] = ((u16::from(src[1]) * 140) >> 8) as u8;
        dst[2] = ((u16::from(src[2]) * 140) >> 8) as u8;
        dst[3] = 255;
    }

    let border_outer = SolidBrush::new(24, 24, 24);
    let border_inner = SolidBrush::new(255, 255, 255);
    let mut state = OverlayState {
        orig_dc: orig.dc,
        dim_dc: dim.dc,
        border_outer: border_outer.0,
        border_inner: border_inner.0,
        width: vw,
        height: vh,
        dragging: false,
        start: (0, 0),
        current: (0, 0),
        selected: None,
    };

    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class_name = super::wide_literal("MiRefCaptureOverlay");
    REGISTER_OVERLAY_CLASS.call_once(|| {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_CROSS) },
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        unsafe { RegisterClassW(&wc) };
    });

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            std::ptr::null(),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            vw,
            vh,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            (&mut state as *mut OverlayState).cast::<c_void>(),
        )
    };
    if hwnd.is_null() {
        return Err(ref_core::i18n::trf("Could not create capture overlay: {error}", &[("error", &std::io::Error::last_os_error().to_string())]));
    }

    unsafe {
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let res = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if res <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let Some((x0, y0, x1, y1)) = state.selected else {
        return Ok(None);
    };
    let cw = (x1 - x0) as usize;
    let ch = (y1 - y0) as usize;
    let stride = (vw as usize) * 4;
    let src = orig.as_slice();
    let mut rgba = vec![0u8; cw * ch * 4];
    for row in 0..ch {
        let src_row = &src[((y0 as usize + row) * stride + (x0 as usize) * 4)..];
        let dst_row = &mut rgba[(row * cw * 4)..((row + 1) * cw * 4)];
        for col in 0..cw {
            let s = col * 4;
            dst_row[s] = src_row[s + 2];
            dst_row[s + 1] = src_row[s + 1];
            dst_row[s + 2] = src_row[s];
            dst_row[s + 3] = 255;
        }
    }

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, cw as u32, ch as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| ref_core::i18n::trf("Could not encode PNG: {error}", &[("error", &e.to_string())]))?;
        writer.write_image_data(&rgba).map_err(|e| ref_core::i18n::trf("Could not encode PNG: {error}", &[("error", &e.to_string())]))?;
    }
    Ok(Some(png_bytes))
}
