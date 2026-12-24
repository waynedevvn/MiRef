//! Windows OLE `IDropTarget` implementation for board and Home drag-and-drop (PureRef parity).
//!
//! Registers per-HWND on both each GPUI host HWND (replacing GPUI's default CF_HDROP-only target)
//! and its DX12 canvas child HWND, reading `CF_HDROP`, `FileGroupDescriptorW` + `FileContents`
//! (Chrome/Edge/Outlook file promises), `"HTML Format"`, PNG/GIF/WebP/JPEG/`CF_DIBV5`/`CF_DIB`,
//! `UniformResourceLocatorW`, and `CF_UNICODETEXT` URLs into the same core `Event::Drop` path
//! as macOS.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared callback context bound to one GPUI parent HWND's OLE drag registration.
pub(super) struct HookCtx<S> {
    pub(super) parent_hwnd: isize,
    pub(super) sink: S,
    pub(super) enabled: Arc<AtomicBool>,
    revoked: AtomicBool,
}

impl<S> HookCtx<S> {
    pub(super) fn new(parent_hwnd: isize, sink: S, enabled: Arc<AtomicBool>) -> Self {
        Self {
            parent_hwnd,
            sink,
            enabled,
            revoked: AtomicBool::new(false),
        }
    }

    /// Mark this registration revoked so any lingering COM callback or background drop worker
    /// becomes a no-op after teardown.
    pub(super) fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    pub(super) fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }

    pub(super) fn is_active(&self) -> bool {
        !self.is_revoked() && self.enabled.load(Ordering::Relaxed)
    }
}

struct DragEntry<S> {
    token: u64,
    ctx: Arc<HookCtx<S>>,
    child_hwnd: Option<isize>,
}

/// HWNDs to revoke from Win32 OLE after removing a parent registration.
pub(super) struct RevokePlan<S> {
    pub(super) parent_hwnd: isize,
    pub(super) child_hwnd: Option<isize>,
    #[allow(dead_code)]
    pub(super) ctx: Arc<HookCtx<S>>,
}

/// Plan returned when attaching a canvas child HWND to an existing parent drag registration.
pub(super) struct ChildAttach<S> {
    pub(super) parent_hwnd: isize,
    pub(super) child_hwnd: isize,
    pub(super) replaced_child: Option<isize>,
    pub(super) ctx: Arc<HookCtx<S>>,
}

/// Per-HWND registry of active parent + canvas-child OLE drop targets with ABA-safe tokens.
pub(super) struct DragRegistry<S> {
    next_token: u64,
    by_parent: HashMap<isize, DragEntry<S>>,
    child_to_parent: HashMap<isize, isize>,
}

impl<S> DragRegistry<S> {
    pub(super) fn new() -> Self {
        Self {
            next_token: 1,
            by_parent: HashMap::new(),
            child_to_parent: HashMap::new(),
        }
    }

    /// Register `parent_hwnd` with `ctx`, returning a monotonic guard token and any replaced
    /// prior registration on the same HWND (whose context is immediately marked revoked).
    pub(super) fn register_parent(
        &mut self,
        parent_hwnd: isize,
        ctx: Arc<HookCtx<S>>,
    ) -> (u64, Option<RevokePlan<S>>) {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let replaced = self.by_parent.remove(&parent_hwnd).map(|old| {
            if let Some(child) = old.child_hwnd {
                self.child_to_parent.remove(&child);
            }
            old.ctx.revoke();
            RevokePlan {
                parent_hwnd,
                child_hwnd: old.child_hwnd,
                ctx: old.ctx,
            }
        });
        self.by_parent.insert(
            parent_hwnd,
            DragEntry {
                token,
                ctx,
                child_hwnd: None,
            },
        );
        (token, replaced)
    }

    /// Bind `child_hwnd` to `parent_hwnd`'s active drag context, if `parent_hwnd` is registered.
    pub(super) fn attach_child(
        &mut self,
        parent_hwnd: isize,
        child_hwnd: isize,
    ) -> Option<ChildAttach<S>> {
        if parent_hwnd == 0 || child_hwnd == 0 {
            return None;
        }
        // Clear any stale mapping if Win32 reused `child_hwnd` under a different parent.
        if let Some(prev_parent) = self.child_to_parent.remove(&child_hwnd)
            && prev_parent != parent_hwnd
            && let Some(prev_entry) = self.by_parent.get_mut(&prev_parent)
            && prev_entry.child_hwnd == Some(child_hwnd)
        {
            prev_entry.child_hwnd = None;
        }
        let entry = self.by_parent.get_mut(&parent_hwnd)?;
        if entry.child_hwnd == Some(child_hwnd) {
            self.child_to_parent.insert(child_hwnd, parent_hwnd);
            return None;
        }
        let replaced_child = entry.child_hwnd.replace(child_hwnd);
        if let Some(old_child) = replaced_child {
            self.child_to_parent.remove(&old_child);
        }
        self.child_to_parent.insert(child_hwnd, parent_hwnd);
        Some(ChildAttach {
            parent_hwnd,
            child_hwnd,
            replaced_child,
            ctx: entry.ctx.clone(),
        })
    }

    /// Detach `child_hwnd` from `parent_hwnd`, returning `true` if it was registered.
    pub(super) fn detach_child(&mut self, parent_hwnd: isize, child_hwnd: isize) -> bool {
        if parent_hwnd == 0 || child_hwnd == 0 {
            return false;
        }
        let Some(entry) = self.by_parent.get_mut(&parent_hwnd) else {
            return false;
        };
        if entry.child_hwnd != Some(child_hwnd) {
            return false;
        }
        entry.child_hwnd = None;
        self.child_to_parent.remove(&child_hwnd);
        true
    }

    /// Unregister `parent_hwnd` only if its current token matches `token` (ABA-safe for RAII `Drop`).
    pub(super) fn unregister_parent_by_token(
        &mut self,
        parent_hwnd: isize,
        token: u64,
    ) -> Option<RevokePlan<S>> {
        if self.by_parent.get(&parent_hwnd).is_none_or(|e| e.token != token) {
            return None;
        }
        self.unregister_parent_on_destroy(parent_hwnd)
    }

    /// Unregister `parent_hwnd` unconditionally on native window destruction (`WM_DESTROY`/`WM_NCDESTROY`).
    pub(super) fn unregister_parent_on_destroy(
        &mut self,
        parent_hwnd: isize,
    ) -> Option<RevokePlan<S>> {
        let entry = self.by_parent.remove(&parent_hwnd)?;
        if let Some(child) = entry.child_hwnd {
            self.child_to_parent.remove(&child);
        }
        entry.ctx.revoke();
        Some(RevokePlan {
            parent_hwnd,
            child_hwnd: entry.child_hwnd,
            ctx: entry.ctx,
        })
    }

    /// Resolve either a parent HWND or a registered canvas child HWND to `(parent_hwnd, ctx)`.
    #[allow(dead_code)]
    pub(super) fn resolve_target(&self, target_hwnd: isize) -> Option<(isize, Arc<HookCtx<S>>)> {
        if let Some(entry) = self.by_parent.get(&target_hwnd) {
            return (!entry.ctx.is_revoked()).then(|| (target_hwnd, entry.ctx.clone()));
        }
        let &parent_hwnd = self.child_to_parent.get(&target_hwnd)?;
        let entry = self.by_parent.get(&parent_hwnd)?;
        (!entry.ctx.is_revoked()).then(|| (parent_hwnd, entry.ctx.clone()))
    }

    #[allow(dead_code)]
    pub(super) fn child_for_parent(&self, parent_hwnd: isize) -> Option<isize> {
        self.by_parent.get(&parent_hwnd).and_then(|e| e.child_hwnd)
    }

    #[allow(dead_code)]
    pub(super) fn len(&self) -> usize {
        self.by_parent.len()
    }
}

/// Convert a Win32 DPI value into a scale factor, defaulting to `1.0` when `dpi == 0`.
pub(super) fn dpi_scale_f64(dpi: u32) -> f64 {
    if dpi > 0 { f64::from(dpi) / 96.0 } else { 1.0 }
}

/// Convert physical client-area pixels `(client_x, client_y)` at `dpi` into logical GPUI DIPs.
pub(super) fn client_px_to_logical(client_x: i32, client_y: i32, dpi: u32) -> [f64; 2] {
    let scale = dpi_scale_f64(dpi);
    [f64::from(client_x) / scale, f64::from(client_y) / scale]
}

/// Convert physical screen coordinates `(screen_x, screen_y)` into logical GPUI DIPs for a window
/// whose physical client origin is `(client_origin_x, client_origin_y)` at per-monitor `dpi`.
#[allow(dead_code)]
pub(super) fn screen_pt_to_logical_with_origin(
    screen_x: i32,
    screen_y: i32,
    client_origin_x: i32,
    client_origin_y: i32,
    dpi: u32,
) -> [f64; 2] {
    client_px_to_logical(screen_x - client_origin_x, screen_y - client_origin_y, dpi)
}

#[cfg(target_os = "windows")]
mod ole {
    use super::{DragRegistry, HookCtx, RevokePlan, client_px_to_logical};
    use super::super::super::{NativeDragEvent, SyncItem, SyncSnapshot};
    use super::super::clipboard::{
        self, CF_FILE_CONTENTS, CF_FILE_GROUP_DESCRIPTOR_A, CF_FILE_GROUP_DESCRIPTOR_W, CF_HTML,
        CF_URL_A, CF_URL_W, LockedGlobal,
    };
    use super::super::OwnerSource;
    use gpui_kit::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use ref_core::drop::{DropFile, RawImage};
    use ref_core::library::{MAX_FILE_BYTES, MAX_MEDIA_FILE_BYTES};
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use windows::Win32::Foundation::{HWND, POINT, POINTL, S_OK};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, IStream,
        STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
    };
    use windows::Win32::System::Ole::{
        CF_DIB, CF_DIBV5, CF_HDROP, CF_TEXT, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY,
        DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleGetClipboard, OleInitialize, RegisterDragDrop,
        ReleaseStgMedium, RevokeDragDrop,
    };
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Shell::{
        CLSID_DragDropHelper, FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORA, FILEDESCRIPTORW,
        FILEGROUPDESCRIPTORA, FILEGROUPDESCRIPTORW, HDROP, IDropTargetHelper,
    };
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    use windows_core::{Ref, implement};

    const MAX_PROMISED_ITEMS: usize = 256;

    type DragSink = Arc<dyn Fn(NativeDragEvent) + Send + Sync>;

    thread_local! {
        static DRAG_REGISTRY: RefCell<DragRegistry<DragSink>> = RefCell::new(DragRegistry::new());
    }

    fn revoke_hwnd_if_alive(raw: isize) {
        if raw == 0 {
            return;
        }
        let hwnd = HWND(raw as *mut _);
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            let _ = unsafe { RevokeDragDrop(hwnd) };
        }
    }

    fn execute_revoke_plan(plan: RevokePlan<DragSink>) {
        if let Some(child_raw) = plan.child_hwnd {
            revoke_hwnd_if_alive(child_raw);
        }
        revoke_hwnd_if_alive(plan.parent_hwnd);
    }

    /// RAII registration of the native Windows OLE `IDropTarget` on one host window and its canvas child.
    pub struct DragHookGuard {
        parent_hwnd: isize,
        token: u64,
    }

    impl DragHookGuard {
        /// Install the OLE `IDropTarget` on `window` (and on its canvas child HWND if already attached).
        pub fn install(
            window: &Window,
            enabled: Arc<AtomicBool>,
            sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
        ) -> Self {
            let Ok(handle) = HasWindowHandle::window_handle(window) else {
                eprintln!("miref: DragHookGuard could not obtain window handle");
                return Self { parent_hwnd: 0, token: 0 };
            };
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                eprintln!("miref: DragHookGuard expected a Win32 window handle");
                return Self { parent_hwnd: 0, token: 0 };
            };
            let parent_raw = handle.hwnd.get();
            if parent_raw == 0 {
                return Self { parent_hwnd: 0, token: 0 };
            }
            super::super::register_owner_hwnd(parent_raw, OwnerSource::Drag);
            let _ = super::super::ensure_parent_subclass(parent_raw);
            let parent_hwnd = HWND(parent_raw as *mut _);

            let ctx: Arc<HookCtx<DragSink>> =
                Arc::new(HookCtx::new(parent_raw, Arc::new(sink), enabled));
            let (token, replaced) = DRAG_REGISTRY
                .with(|reg| reg.borrow_mut().register_parent(parent_raw, ctx.clone()));
            if let Some(old_plan) = replaced {
                execute_revoke_plan(old_plan);
            }

            // GPUI calls OleInitialize on the main thread; ensure it is initialized without balancing
            // OleUninitialize so we never tear down GPUI's OLE apartment.
            let _ = unsafe { OleInitialize(None) };
            register_target_on(parent_hwnd, parent_hwnd, ctx, "parent");

            if let Some(child_raw) = super::super::canvas_child_hwnd_raw(parent_raw) {
                register_child_hwnd(parent_raw, child_raw);
            }

            Self { parent_hwnd: parent_raw, token }
        }
    }

    impl Drop for DragHookGuard {
        fn drop(&mut self) {
            if self.parent_hwnd == 0 || self.token == 0 {
                return;
            }
            let plan = DRAG_REGISTRY.with(|reg| {
                reg.borrow_mut()
                    .unregister_parent_by_token(self.parent_hwnd, self.token)
            });
            if let Some(plan) = plan {
                execute_revoke_plan(plan);
                super::super::unregister_owner_hwnd(self.parent_hwnd, OwnerSource::Drag);
            }
        }
    }

    /// Register the owning parent's active OLE `IDropTarget` on its newly created canvas child HWND.
    pub(in super::super) fn register_child_hwnd(parent_raw: isize, child_raw: isize) {
        let attach =
            DRAG_REGISTRY.with(|reg| reg.borrow_mut().attach_child(parent_raw, child_raw));
        let Some(attach) = attach else {
            return;
        };
        if let Some(old_child) = attach.replaced_child {
            revoke_hwnd_if_alive(old_child);
        }
        let child_hwnd = HWND(attach.child_hwnd as *mut _);
        let parent_hwnd = HWND(attach.parent_hwnd as *mut _);
        register_target_on(child_hwnd, parent_hwnd, attach.ctx, "canvas child");
    }

    /// Detach and revoke OLE drag-drop for one canvas child HWND without affecting its parent or siblings.
    pub(in super::super) fn unregister_child_hwnd(parent_raw: isize, child_raw: isize) {
        let detached =
            DRAG_REGISTRY.with(|reg| reg.borrow_mut().detach_child(parent_raw, child_raw));
        if detached {
            revoke_hwnd_if_alive(child_raw);
        }
    }

    /// Tear down OLE drag-drop registrations for `parent_raw` (and its child) on native window destroy.
    pub(in super::super) fn unregister_window_hwnd(parent_raw: isize) {
        if parent_raw == 0 {
            return;
        }
        let plan = DRAG_REGISTRY.with(|reg| reg.borrow_mut().unregister_parent_on_destroy(parent_raw));
        if let Some(plan) = plan {
            execute_revoke_plan(plan);
        }
    }

    fn register_target_on(
        target_hwnd: HWND,
        parent_hwnd: HWND,
        ctx: Arc<HookCtx<DragSink>>,
        label: &str,
    ) {
        // GPUI registers its own CF_HDROP-only IDropTarget during window creation; revoke it first.
        let _ = unsafe { RevokeDragDrop(target_hwnd) };
        let helper: Option<IDropTargetHelper> =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        let handler: IDropTarget = MiRefDropTarget {
            target_hwnd,
            parent_hwnd,
            ctx,
            helper,
            accepted: Cell::new(false),
        }
        .into();
        match unsafe { RegisterDragDrop(target_hwnd, &handler) } {
            Ok(()) => {
                eprintln!("miref: registered OLE IDropTarget on {label} HWND={target_hwnd:?}");
            }
            Err(err) => {
                eprintln!(
                    "miref: RegisterDragDrop failed on {label} HWND={target_hwnd:?}: {err}"
                );
            }
        }
    }

    #[implement(IDropTarget)]
    struct MiRefDropTarget {
        target_hwnd: HWND,
        parent_hwnd: HWND,
        ctx: Arc<HookCtx<DragSink>>,
        helper: Option<IDropTargetHelper>,
        accepted: Cell<bool>,
    }

    #[allow(non_snake_case)]
    impl IDropTarget_Impl for MiRefDropTarget_Impl {
        fn DragEnter(
            &self,
            pdataobj: Ref<'_, IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows_core::Result<()> {
            if self.ctx.is_revoked() {
                self.accepted.set(false);
                if !pdweffect.is_null() {
                    unsafe { *pdweffect = DROPEFFECT_NONE };
                }
                return Ok(());
            }
            let data_obj = pdataobj.ok()?;
            let cursor = POINT { x: pt.x, y: pt.y };
            let preview = if self.ctx.is_active() {
                inspect_data_object(data_obj)
            } else {
                None
            };
            let effect = if let Some(preview) = preview {
                self.accepted.set(true);
                (self.ctx.sink)(NativeDragEvent::Entered(preview));
                DROPEFFECT_COPY
            } else {
                self.accepted.set(false);
                DROPEFFECT_NONE
            };
            if !pdweffect.is_null() {
                unsafe { *pdweffect = effect };
            }
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.DragEnter(self.target_hwnd, data_obj, &cursor, effect) };
            }
            Ok(())
        }

        fn DragOver(
            &self,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows_core::Result<()> {
            let cursor = POINT { x: pt.x, y: pt.y };
            let effect = if self.accepted.get() && self.ctx.is_active() {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            if !pdweffect.is_null() {
                unsafe { *pdweffect = effect };
            }
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.DragOver(&cursor, effect) };
            }
            Ok(())
        }

        fn DragLeave(&self) -> windows_core::Result<()> {
            let was_accepted = self.accepted.replace(false);
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.DragLeave() };
            }
            if was_accepted && !self.ctx.is_revoked() {
                (self.ctx.sink)(NativeDragEvent::Exited);
            }
            Ok(())
        }

        fn Drop(
            &self,
            pdataobj: Ref<'_, IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows_core::Result<()> {
            self.accepted.set(false);
            if self.ctx.is_revoked() {
                if !pdweffect.is_null() {
                    unsafe { *pdweffect = DROPEFFECT_NONE };
                }
                return Ok(());
            }
            (self.ctx.sink)(NativeDragEvent::Exited);

            let data_obj = pdataobj.ok()?;
            let cursor = POINT { x: pt.x, y: pt.y };
            if !self.ctx.is_active() {
                if !pdweffect.is_null() {
                    unsafe { *pdweffect = DROPEFFECT_NONE };
                }
                return Ok(());
            }

            // Read all OLE formats (including IStream FileContents) synchronously on the STA thread
            // before Drop returns and the drag source releases its IDataObject.
            let snapshot = extract_data_object(data_obj);
            let effect = if snapshot.is_empty() { DROPEFFECT_NONE } else { DROPEFFECT_COPY };
            if !pdweffect.is_null() {
                unsafe { *pdweffect = effect };
            }
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.Drop(data_obj, &cursor, effect) };
            }
            if snapshot.is_empty() || self.ctx.is_revoked() {
                return Ok(());
            }

            let at = screen_to_logical(self.parent_hwnd, self.target_hwnd, *pt);
            if !snapshot.has_local_paths() {
                let payload = snapshot.into_payload_no_files(at, false);
                if !self.ctx.is_revoked() {
                    (self.ctx.sink)(NativeDragEvent::Dropped(payload));
                }
                return Ok(());
            }

            let linkable_paths = snapshot.linkable_local_paths();
            let ctx = self.ctx.clone();
            let _ = std::thread::Builder::new().name("miref-drop".into()).spawn(move || {
                let payload = snapshot.finish_with_files(Vec::new(), Vec::new(), at, false);
                if !ctx.is_revoked() {
                    if linkable_paths.is_empty() {
                        (ctx.sink)(NativeDragEvent::Dropped(payload));
                    } else {
                        (ctx.sink)(NativeDragEvent::DroppedWithPaths { payload, paths: linkable_paths });
                    }
                }
            });
            Ok(())
        }
    }

    fn screen_to_logical(parent_hwnd: HWND, target_hwnd: HWND, pt: POINTL) -> Option<[f64; 2]> {
        let mut client = POINT { x: pt.x, y: pt.y };
        if !unsafe { ScreenToClient(parent_hwnd, &mut client) }.as_bool() {
            return None;
        }
        let mut dpi = unsafe { GetDpiForWindow(parent_hwnd) };
        if dpi == 0 && target_hwnd != parent_hwnd {
            dpi = unsafe { GetDpiForWindow(target_hwnd) };
        }
        Some(client_px_to_logical(client.x, client.y, dpi))
    }

    fn formatetc_hglobal(format: u32) -> FORMATETC {
        FORMATETC {
            cfFormat: format as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }

    fn has_hglobal_format(data_obj: &IDataObject, format: u32) -> bool {
        if format == 0 {
            return false;
        }
        let fmt = formatetc_hglobal(format);
        unsafe { data_obj.QueryGetData(&fmt) == S_OK }
    }

    fn read_hglobal_bytes(data_obj: &IDataObject, format: u32) -> Option<Vec<u8>> {
        if format == 0 {
            return None;
        }
        let fmt = formatetc_hglobal(format);
        let mut medium = unsafe { data_obj.GetData(&fmt) }.ok()?;
        let bytes = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let hglobal = unsafe { medium.u.hGlobal };
            LockedGlobal::lock(hglobal).map(|locked| locked.as_bytes().to_vec())
        } else {
            None
        };
        unsafe { ReleaseStgMedium(&mut medium) };
        bytes.filter(|b| !b.is_empty())
    }

    fn read_data_hdrop(data_obj: &IDataObject) -> Vec<PathBuf> {
        let fmt = formatetc_hglobal(CF_HDROP.0 as u32);
        let Ok(mut medium) = (unsafe { data_obj.GetData(&fmt) }) else {
            return Vec::new();
        };
        let paths = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let hglobal = unsafe { medium.u.hGlobal };
            LockedGlobal::lock(hglobal)
                .map(|locked| {
                    clipboard::read_hdrop_paths(HDROP(locked.as_bytes().as_ptr() as *mut _))
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        unsafe { ReleaseStgMedium(&mut medium) };
        paths
    }

    struct FileDescriptorInfo {
        name: String,
        is_dir: bool,
        size: Option<u64>,
    }

    fn read_file_group_descriptors(data_obj: &IDataObject) -> Vec<FileDescriptorInfo> {
        if let Some(bytes) = read_hglobal_bytes(data_obj, *CF_FILE_GROUP_DESCRIPTOR_W) {
            let parsed = parse_file_group_descriptor_w(&bytes);
            if !parsed.is_empty() {
                return parsed;
            }
        }
        if let Some(bytes) = read_hglobal_bytes(data_obj, *CF_FILE_GROUP_DESCRIPTOR_A) {
            return parse_file_group_descriptor_a(&bytes);
        }
        Vec::new()
    }

    fn parse_file_group_descriptor_w(bytes: &[u8]) -> Vec<FileDescriptorInfo> {
        let items_offset = std::mem::offset_of!(FILEGROUPDESCRIPTORW, fgd);
        if bytes.len() < items_offset {
            return Vec::new();
        }
        let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let count = count.min(MAX_PROMISED_ITEMS);
        let stride = std::mem::size_of::<FILEDESCRIPTORW>();
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let start = items_offset + i * stride;
            let Some(slice) = bytes.get(start..start + stride) else { break };
            // SAFETY: `slice` has exact size `size_of::<FILEDESCRIPTORW>()` and we use `read_unaligned`.
            let desc: FILEDESCRIPTORW = unsafe { std::ptr::read_unaligned(slice.as_ptr().cast()) };
            let file_name = desc.cFileName;
            let name_len = file_name.iter().position(|&c| c == 0).unwrap_or(file_name.len());
            let raw_name = String::from_utf16_lossy(&file_name[..name_len]);
            let name = clean_promised_name(&raw_name);
            let dw_flags = desc.dwFlags;
            let dw_attrs = desc.dwFileAttributes;
            let is_dir = (dw_flags & FD_ATTRIBUTES.0 as u32) != 0
                && (dw_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let size = ((dw_flags & FD_FILESIZE.0 as u32) != 0)
                .then(|| (u64::from(desc.nFileSizeHigh) << 32) | u64::from(desc.nFileSizeLow));
            out.push(FileDescriptorInfo { name, is_dir, size });
        }
        out
    }

    fn parse_file_group_descriptor_a(bytes: &[u8]) -> Vec<FileDescriptorInfo> {
        let items_offset = std::mem::offset_of!(FILEGROUPDESCRIPTORA, fgd);
        if bytes.len() < items_offset {
            return Vec::new();
        }
        let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let count = count.min(MAX_PROMISED_ITEMS);
        let stride = std::mem::size_of::<FILEDESCRIPTORA>();
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let start = items_offset + i * stride;
            let Some(slice) = bytes.get(start..start + stride) else { break };
            let desc: FILEDESCRIPTORA = unsafe { std::ptr::read_unaligned(slice.as_ptr().cast()) };
            let file_name = desc.cFileName;
            let raw_bytes: &[u8] =
                unsafe { std::slice::from_raw_parts(file_name.as_ptr().cast(), file_name.len()) };
            let name_len = raw_bytes.iter().position(|&b| b == 0).unwrap_or(raw_bytes.len());
            let raw_name = String::from_utf8_lossy(&raw_bytes[..name_len]);
            let name = clean_promised_name(&raw_name);
            let dw_flags = desc.dwFlags;
            let dw_attrs = desc.dwFileAttributes;
            let is_dir = (dw_flags & FD_ATTRIBUTES.0 as u32) != 0
                && (dw_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let size = ((dw_flags & FD_FILESIZE.0 as u32) != 0)
                .then(|| (u64::from(desc.nFileSizeHigh) << 32) | u64::from(desc.nFileSizeLow));
            out.push(FileDescriptorInfo { name, is_dir, size });
        }
        out
    }

    fn clean_promised_name(raw: &str) -> String {
        let base = raw.rsplit(['\\', '/']).next().unwrap_or(raw).trim();
        if base.is_empty() { "image".into() } else { base.to_owned() }
    }

    fn read_file_contents(
        data_obj: &IDataObject,
        index: i32,
        total_items: usize,
        declared_size: Option<u64>,
        limit: u64,
    ) -> Option<Vec<u8>> {
        let cf = *CF_FILE_CONTENTS;
        if cf == 0 {
            return None;
        }
        let mut fmt = FORMATETC {
            cfFormat: cf as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: index,
            tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32,
        };
        let medium = unsafe { data_obj.GetData(&fmt) }.or_else(|err| {
            if total_items == 1 && index == 0 {
                fmt.lindex = -1;
                unsafe { data_obj.GetData(&fmt) }
            } else {
                Err(err)
            }
        });
        let mut medium = match medium {
            Ok(m) => m,
            Err(err) => {
                eprintln!("miref: FileContents[{index}] GetData failed: {err}");
                return None;
            }
        };

        let bytes = if medium.tymed == TYMED_ISTREAM.0 as u32 {
            // SAFETY: `tymed == TYMED_ISTREAM` guarantees `medium.u.pstm` is the active union field.
            let stream_opt: &Option<IStream> = unsafe { &*medium.u.pstm };
            stream_opt.as_ref().and_then(|stream| read_istream(stream, limit))
        } else if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let hglobal = unsafe { medium.u.hGlobal };
            LockedGlobal::lock(hglobal).map(|locked| {
                let slice = locked.as_bytes();
                let capped_len = match declared_size {
                    Some(sz) if sz > 0 && (sz as usize) <= slice.len() => sz as usize,
                    _ => slice.len(),
                };
                let max_len = (limit + 1) as usize;
                slice[..capped_len.min(max_len)].to_vec()
            })
        } else {
            None
        };

        unsafe { ReleaseStgMedium(&mut medium) };
        bytes.filter(|b| !b.is_empty())
    }

    fn read_istream(stream: &IStream, limit: u64) -> Option<Vec<u8>> {
        // Best-effort rewind to start of stream in case the source left the cursor moved.
        let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
        let cap = limit.saturating_add(1) as usize;
        let mut out = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            let hr =
                unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read)) };
            if hr.is_err() || read == 0 {
                break;
            }
            let n = (read as usize).min(cap.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..n]);
            if out.len() >= cap {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Inspect `IDataObject` during `DragEnter` (without pulling `FileContents` streams) to decide
    /// acceptance and an optional `(filename, extra_count)` preview label for the drop overlay.
    fn inspect_data_object(data_obj: &IDataObject) -> Option<Option<(String, usize)>> {
        // 1. Local files (CF_HDROP).
        if has_hglobal_format(data_obj, CF_HDROP.0 as u32) {
            let paths = read_data_hdrop(data_obj);
            if let Some(first) = paths.first() {
                let label = first
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| (n.to_owned(), paths.len().saturating_sub(1)));
                return Some(label);
            }
        }

        // 2. File promises (FileGroupDescriptorW / FileGroupDescriptor).
        let descriptors = read_file_group_descriptors(data_obj);
        if !descriptors.is_empty() {
            let media_names: Vec<&str> = descriptors
                .iter()
                .filter(|d| !d.is_dir && !d.name.to_ascii_lowercase().ends_with(".url"))
                .map(|d| d.name.as_str())
                .collect();
            if let Some(&first) = media_names.first() {
                return Some(Some((first.to_owned(), media_names.len().saturating_sub(1))));
            }
            // Only .url shortcuts in the descriptor: accept and try URL preview.
            return Some(preview_from_url_formats(data_obj));
        }

        // 3. Raw images (PNG/GIF/WebP/JPEG/CF_DIBV5/CF_DIB).
        let has_image = clipboard::registered_image_formats()
            .iter()
            .any(|(fmt, _)| has_hglobal_format(data_obj, *fmt))
            || has_hglobal_format(data_obj, CF_DIBV5.0 as u32)
            || has_hglobal_format(data_obj, CF_DIB.0 as u32);
        if has_image {
            return Some(preview_from_url_formats(data_obj));
        }

        // 4. Web URLs (UniformResourceLocatorW / UniformResourceLocator).
        if has_hglobal_format(data_obj, *CF_URL_W) || has_hglobal_format(data_obj, *CF_URL_A) {
            return Some(preview_from_url_formats(data_obj));
        }

        // 5. HTML ("HTML Format"): accept only when it contains a media tag (matching macOS).
        if let Some(bytes) = read_hglobal_bytes(data_obj, *CF_HTML)
            && let Some(html) = clipboard::parse_cf_html(&bytes)
            && clipboard::html_has_media_tag(&html)
        {
            return Some(None);
        }

        // 6. Plain text: accept on drag only when it is a valid http:// or https:// URL.
        let text = read_hglobal_bytes(data_obj, CF_UNICODETEXT.0 as u32)
            .and_then(|b| clipboard::decode_utf16_nul(&b))
            .or_else(|| {
                read_hglobal_bytes(data_obj, CF_TEXT.0 as u32)
                    .and_then(|b| clipboard::decode_utf8_nul(&b))
            });
        if let Some(url) = text
            .as_deref()
            .and_then(|t| ref_core::media::validate_http_url(t.trim()).ok())
        {
            return Some(clipboard::url_preview_label(&url).map(|name| (name, 0)));
        }

        None
    }

    fn preview_from_url_formats(data_obj: &IDataObject) -> Option<(String, usize)> {
        let raw = read_hglobal_bytes(data_obj, *CF_URL_W)
            .and_then(|b| clipboard::decode_utf16_nul(&b))
            .or_else(|| {
                read_hglobal_bytes(data_obj, *CF_URL_A).and_then(|b| clipboard::decode_utf8_nul(&b))
            })?;
        let trimmed = raw.trim();
        if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
            let path = clipboard::file_url_to_windows_path(trimmed)?;
            let name = path.file_name()?.to_str()?.to_owned();
            return Some((name, 0));
        }
        let valid = ref_core::media::validate_http_url(trimmed).ok()?;
        clipboard::url_preview_label(&valid).map(|label| (label, 0))
    }

    /// File promises on the clipboard, read like a drop's: promised files plus the URLs (or local paths)
    /// of promised `.url` shortcuts. Needs OLE on this thread (the UI STA); anywhere else
    /// `OleGetClipboard` fails and nothing is read.
    pub(in super::super) fn clipboard_promised_files() -> SyncItem {
        let available = [*CF_FILE_GROUP_DESCRIPTOR_W, *CF_FILE_GROUP_DESCRIPTOR_A]
            .into_iter()
            .any(|fmt| unsafe { IsClipboardFormatAvailable(fmt) }.is_ok());
        if !available {
            return SyncItem::default();
        }
        let Ok(data_obj) = (unsafe { OleGetClipboard() }) else { return SyncItem::default() };
        let mut item = SyncItem::default();
        read_promised_files(&data_obj, &mut item);
        item
    }

    /// File promises (`FileGroupDescriptorW` + `FileContents`), each bounded by its size limit; a
    /// promised `.url` shortcut becomes a URL.
    fn read_promised_files(data_obj: &IDataObject, item: &mut SyncItem) {
        let descriptors = read_file_group_descriptors(data_obj);
        let total = descriptors.len();
        for (idx, desc) in descriptors.into_iter().enumerate() {
            if desc.is_dir {
                continue;
            }
            let is_board = matches!(
                desc.name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str(),
                "pur" | "mir"
            );
            let limit = if is_board { MAX_FILE_BYTES } else { MAX_MEDIA_FILE_BYTES };
            if let Some(bytes) = read_file_contents(data_obj, idx as i32, total, desc.size, limit) {
                if desc.name.to_ascii_lowercase().ends_with(".url") {
                    if let Some(url) = clipboard::parse_internet_shortcut_url(&bytes) {
                        clipboard::push_url_or_file(item, &url);
                    }
                } else {
                    item.promised_files.push(DropFile { name: desc.name, bytes });
                }
            }
        }
    }

    fn extract_data_object(data_obj: &IDataObject) -> SyncSnapshot {
        let mut item = SyncItem::default();

        // 1. File promises (FileGroupDescriptorW + FileContents).
        read_promised_files(data_obj, &mut item);

        // 2. Local files (CF_HDROP).
        if has_hglobal_format(data_obj, CF_HDROP.0 as u32) {
            item.local_paths = read_data_hdrop(data_obj);
        }

        // 3. Raw images (registered encoded formats, then CF_DIBV5 > CF_DIB).
        for (fmt, uti) in clipboard::registered_image_formats() {
            if let Some(bytes) = read_hglobal_bytes(data_obj, fmt)
                && ref_core::library::probe_media(&bytes).is_some_and(|(mime, _, _)| mime.starts_with("image/"))
            {
                item.images.push(RawImage { uti: uti.to_owned(), bytes });
                break;
            }
        }
        if item.images.is_empty() {
            for dib_fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
                if let Some(bytes) = read_hglobal_bytes(data_obj, dib_fmt)
                    && let Some(raw) = clipboard::dib_to_raw_image(&bytes)
                {
                    item.images.push(raw);
                    break;
                }
            }
        }

        // 4. Web URLs (UniformResourceLocatorW / UniformResourceLocator).
        let raw_url = read_hglobal_bytes(data_obj, *CF_URL_W)
            .and_then(|b| clipboard::decode_utf16_nul(&b))
            .or_else(|| {
                read_hglobal_bytes(data_obj, *CF_URL_A).and_then(|b| clipboard::decode_utf8_nul(&b))
            });
        if let Some(url) = raw_url {
            clipboard::push_url_or_file(&mut item, &url);
        }

        // 5. HTML ("HTML Format").
        if let Some(bytes) = read_hglobal_bytes(data_obj, *CF_HTML)
            && let Some(html) = clipboard::parse_cf_html(&bytes)
        {
            item.html.push(html);
        }

        // 6. Plain text (CF_UNICODETEXT / CF_TEXT).
        let text = read_hglobal_bytes(data_obj, CF_UNICODETEXT.0 as u32)
            .and_then(|b| clipboard::decode_utf16_nul(&b))
            .or_else(|| {
                read_hglobal_bytes(data_obj, CF_TEXT.0 as u32)
                    .and_then(|b| clipboard::decode_utf8_nul(&b))
            });
        if let Some(text) = text
            && !text.is_empty()
        {
            item.text = Some(text);
        }

        if item.promised_files.is_empty()
            && item.local_paths.is_empty()
            && item.images.is_empty()
            && item.urls.is_empty()
            && item.html.is_empty()
            && item.text.as_deref().is_none_or(|t| t.is_empty())
        {
            return SyncSnapshot::default();
        }
        SyncSnapshot { items: vec![item] }
    }
}

#[cfg(target_os = "windows")]
pub use ole::DragHookGuard;

#[cfg(target_os = "windows")]
pub(super) use ole::{clipboard_promised_files, register_child_hwnd, unregister_child_hwnd, unregister_window_hwnd};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type EventLog = Arc<Mutex<Vec<(&'static str, [f64; 2])>>>;
    type TestSink = Arc<dyn Fn([f64; 2]) + Send + Sync>;

    fn make_ctx(parent: isize, tag: &'static str, log: &EventLog) -> Arc<HookCtx<TestSink>> {
        let log = log.clone();
        let sink: TestSink = Arc::new(move |pt| log.lock().unwrap().push((tag, pt)));
        Arc::new(HookCtx::new(parent, sink, Arc::new(AtomicBool::new(true))))
    }

    #[test]
    fn register_a_b_destroy_a_routes_b_and_revokes_a_aba_safe() {
        let mut reg = DragRegistry::<TestSink>::new();
        let log: EventLog = Arc::new(Mutex::new(Vec::new()));
        let (parent_a, child_a) = (0x1001, 0x2001);
        let (parent_b, child_b) = (0x1002, 0x2002);

        let ctx_a = make_ctx(parent_a, "A", &log);
        let ctx_b = make_ctx(parent_b, "B", &log);

        let (tok_a, replaced) = reg.register_parent(parent_a, ctx_a.clone());
        assert!(replaced.is_none());
        let attach_a = reg.attach_child(parent_a, child_a).expect("attach A child");
        assert_eq!(attach_a.parent_hwnd, parent_a);
        assert_eq!(attach_a.child_hwnd, child_a);

        let (tok_b, replaced) = reg.register_parent(parent_b, ctx_b.clone());
        assert!(replaced.is_none());
        let attach_b = reg.attach_child(parent_b, child_b).expect("attach B child");
        assert_eq!(attach_b.parent_hwnd, parent_b);
        assert_eq!(attach_b.child_hwnd, child_b);
        assert_eq!(reg.len(), 2);

        // Destroy A via RAII token drop.
        let plan_a = reg.unregister_parent_by_token(parent_a, tok_a).expect("plan A");
        assert_eq!(plan_a.parent_hwnd, parent_a);
        assert_eq!(plan_a.child_hwnd, Some(child_a));
        assert!(ctx_a.is_revoked());
        assert!(!ctx_a.is_active());
        assert!(reg.resolve_target(parent_a).is_none());
        assert!(reg.resolve_target(child_a).is_none());

        // B remains intact on both parent and child targets.
        let (resolved_p, resolved_ctx) = reg.resolve_target(child_b).expect("B child live");
        assert_eq!(resolved_p, parent_b);
        assert!(resolved_ctx.is_active());
        (resolved_ctx.sink)([42.0, 84.0]);
        let (resolved_p2, resolved_ctx2) = reg.resolve_target(parent_b).expect("B parent live");
        assert_eq!(resolved_p2, parent_b);
        (resolved_ctx2.sink)([10.0, 20.0]);
        assert_eq!(*log.lock().unwrap(), vec![("B", [42.0, 84.0]), ("B", [10.0, 20.0])]);

        // ABA safety: reuse parent_a HWND with a fresh context, then attempt stale drop with tok_a.
        let ctx_a2 = make_ctx(parent_a, "A2", &log);
        let (tok_a2, replaced) = reg.register_parent(parent_a, ctx_a2.clone());
        assert!(replaced.is_none());
        assert_ne!(tok_a, tok_a2);
        assert!(reg.unregister_parent_by_token(parent_a, tok_a).is_none());
        assert!(!ctx_a2.is_revoked());
        assert!(reg.resolve_target(parent_a).is_some());

        // Destroy B via WM_DESTROY path; subsequent guard Drop with tok_b is an idempotent no-op.
        let plan_b = reg.unregister_parent_on_destroy(parent_b).expect("destroy B");
        assert_eq!(plan_b.child_hwnd, Some(child_b));
        assert!(ctx_b.is_revoked());
        assert!(reg.unregister_parent_by_token(parent_b, tok_b).is_none());
    }

    #[test]
    fn mixed_dpi_child_drops_convert_using_owning_window_origin_and_dpi() {
        let mut reg = DragRegistry::<TestSink>::new();
        let log: EventLog = Arc::new(Mutex::new(Vec::new()));

        struct MonitorWindow {
            parent: isize,
            child: isize,
            origin: (i32, i32),
            dpi: u32,
            tag: &'static str,
        }
        let wins = [
            // Primary 100% (96 DPI)
            MonitorWindow { parent: 0xA0, child: 0xA1, origin: (100, 50), dpi: 96, tag: "A_100" },
            // Secondary right 150% (144 DPI)
            MonitorWindow { parent: 0xB0, child: 0xB1, origin: (1920, 120), dpi: 144, tag: "B_150" },
            // Secondary left negative coordinates 200% (192 DPI)
            MonitorWindow { parent: 0xC0, child: 0xC1, origin: (-2560, 40), dpi: 192, tag: "C_200" },
        ];

        for w in &wins {
            let ctx = make_ctx(w.parent, w.tag, &log);
            reg.register_parent(w.parent, ctx);
            assert!(reg.attach_child(w.parent, w.child).is_some());
        }

        let dispatch_child_drop = |reg: &DragRegistry<TestSink>, child_hwnd: isize, screen: (i32, i32)| {
            let Some((parent_hwnd, ctx)) = reg.resolve_target(child_hwnd) else {
                return false;
            };
            let w = wins.iter().find(|w| w.parent == parent_hwnd).unwrap();
            let logical =
                screen_pt_to_logical_with_origin(screen.0, screen.1, w.origin.0, w.origin.1, w.dpi);
            (ctx.sink)(logical);
            true
        };

        assert!(dispatch_child_drop(&reg, 0xA1, (250, 200))); // +150,+150 @ 1.0x
        assert!(dispatch_child_drop(&reg, 0xB1, (2220, 270))); // +300,+150 @ 1.5x -> (200, 100)
        assert!(dispatch_child_drop(&reg, 0xC1, (-2160, 240))); // +400,+200 @ 2.0x -> (200, 100)

        // Destroy A, verify child A drop is ignored while mixed-DPI B and C keep routing.
        assert!(reg.unregister_parent_on_destroy(0xA0).is_some());
        assert!(!dispatch_child_drop(&reg, 0xA1, (250, 200)));
        assert!(dispatch_child_drop(&reg, 0xB1, (2070, 195))); // +150,+75 @ 1.5x -> (100, 50)

        assert_eq!(
            *log.lock().unwrap(),
            vec![
                ("A_100", [150.0, 150.0]),
                ("B_150", [200.0, 100.0]),
                ("C_200", [200.0, 100.0]),
                ("B_150", [100.0, 50.0]),
            ]
        );

        // Zero DPI falls back safely to 1.0x scale.
        assert_eq!(client_px_to_logical(120, 60, 0), [120.0, 60.0]);
    }
}
