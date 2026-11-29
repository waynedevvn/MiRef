//! Windows native file dialogs (open with extension filter, save), open URL, and reveal in Explorer.

/// Resolve the modal owner HWND for a Windows file/folder dialog.
///
/// If an explicit owner HWND was supplied, it is used only while it remains a live window
/// (returning `None` if it closed before the dialog thread ran, so we never pass a dead HWND
/// or unexpectedly attach modality to an unrelated window). When no explicit owner was given,
/// falls back to the newest live registered application window.
pub(super) fn resolve_dialog_owner(
    explicit_owner: Option<isize>,
    fallback_owner: impl FnOnce() -> Option<isize>,
    is_valid: impl Fn(isize) -> bool,
) -> Option<isize> {
    if let Some(raw) = explicit_owner {
        return (raw != 0 && is_valid(raw)).then_some(raw);
    }
    let fallback = fallback_owner()?;
    (fallback != 0 && is_valid(fallback)).then_some(fallback)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::resolve_dialog_owner;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
        FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileOpenDialog,
        IFileSaveDialog, ILCreateFromPathW, ILFree, IShellItem, SHCreateItemFromParsingName,
        SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_SHOWNORMAL};
    use windows_core::{HRESULT, HSTRING, PCWSTR, w};

    struct ComGuard;

    impl ComGuard {
        fn init(flags: COINIT) -> Option<Self> {
            // S_OK or S_FALSE both require a matching CoUninitialize on this thread.
            let hr = unsafe { CoInitializeEx(None, flags) };
            if hr.is_ok() {
                Some(Self)
            } else {
                eprintln!("miref: CoInitializeEx failed: {hr:?}");
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn clean_windows_path(path: &Path) -> String {
        let raw = path.to_string_lossy();
        raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned()
    }

    fn is_window_alive(raw: isize) -> bool {
        raw != 0 && unsafe { IsWindow(Some(HWND(raw as *mut _))).as_bool() }
    }

    fn resolve_owner_hwnd(explicit_owner: Option<isize>) -> Option<HWND> {
        let raw = resolve_dialog_owner(
            explicit_owner,
            super::super::fallback_owner_hwnd_raw,
            is_window_alive,
        )?;
        Some(HWND(raw as *mut _))
    }

    /// Open a native Windows `IFileOpenDialog` owned by `owner_hwnd` (or the latest live window
    /// when `None`) on a dedicated STA thread so the GPUI message loop keeps pumping.
    pub fn open_file_dialog_for_owner(
        owner_hwnd: Option<isize>,
        extensions: &[String],
        multiple: bool,
        start: Option<PathBuf>,
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        let (tx, rx) = async_channel::bounded(1);
        let extensions: Vec<String> = extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        let spawned = std::thread::Builder::new()
            .name("miref-file-open".into())
            .spawn(move || {
                let owner = resolve_owner_hwnd(owner_hwnd);
                let result = run_open_dialog(&extensions, multiple, start.as_deref(), owner);
                let _ = tx.try_send(result);
            });
        if let Err(err) = spawned {
            eprintln!("miref: failed to spawn open file dialog thread: {err}");
        }
        rx
    }

    /// Open a native Windows `IFileOpenDialog` filtered to `extensions` on a dedicated STA thread
    /// so the GPUI message loop keeps pumping while the modal dialog runs.
    pub fn open_file_dialog(
        extensions: &[String],
        multiple: bool,
        start: Option<PathBuf>,
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        open_file_dialog_for_owner(None, extensions, multiple, start)
    }

    fn run_open_dialog(
        extensions: &[String],
        multiple: bool,
        start: Option<&Path>,
        owner: Option<HWND>,
    ) -> Option<Vec<PathBuf>> {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED)?;
        let dialog: IFileOpenDialog =
            match unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) } {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("miref: CoCreateInstance(FileOpenDialog) failed: {err}");
                    return None;
                }
            };

        let mut options = FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM;
        if multiple {
            options |= FOS_ALLOWMULTISELECT;
        }
        if let Err(err) = unsafe { dialog.SetOptions(options) } {
            eprintln!("miref: IFileOpenDialog::SetOptions failed: {err}");
        }

        if let Some(canon) = start.and_then(|d| d.canonicalize().ok()) {
            let dir_h = HSTRING::from(clean_windows_path(&canon));
            if let Ok(folder) =
                unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&dir_h, None) }
            {
                let _ = unsafe { dialog.SetFolder(&folder) };
            }
        }

        if !extensions.is_empty() {
            let is_board_only = extensions
                .iter()
                .all(|e| matches!(e.as_str(), "pur" | "mir"));
            let label = if is_board_only {
                HSTRING::from(ref_core::i18n::tr("MiRef & PureRef boards").as_ref())
            } else {
                HSTRING::from(ref_core::i18n::tr("Supported files").as_ref())
            };
            let pattern = extensions
                .iter()
                .map(|e| format!("*.{e}"))
                .collect::<Vec<_>>()
                .join(";");
            let pattern_h = HSTRING::from(&pattern);
            let all_label = HSTRING::from(ref_core::i18n::tr("All files").as_ref());
            let all_pattern = HSTRING::from("*.*");
            let specs = [
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(label.as_ptr()),
                    pszSpec: PCWSTR(pattern_h.as_ptr()),
                },
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(all_label.as_ptr()),
                    pszSpec: PCWSTR(all_pattern.as_ptr()),
                },
            ];
            if let Err(err) = unsafe { dialog.SetFileTypes(&specs) } {
                eprintln!("miref: IFileOpenDialog::SetFileTypes failed: {err}");
            } else {
                let _ = unsafe { dialog.SetFileTypeIndex(1) };
            }
        }

        if let Err(err) = unsafe { dialog.Show(owner) } {
            if err.code() != HRESULT::from_win32(ERROR_CANCELLED.0) {
                eprintln!("miref: IFileOpenDialog::Show failed: {err}");
            }
            return None;
        }

        let results = match unsafe { dialog.GetResults() } {
            Ok(r) => r,
            Err(err) => {
                eprintln!("miref: IFileOpenDialog::GetResults failed: {err}");
                return None;
            }
        };
        let count = unsafe { results.GetCount() }.unwrap_or(0);
        if count == 0 {
            return None;
        }
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(item) = unsafe { results.GetItemAt(i) }
                && let Some(path) = shell_item_path(&item)
            {
                paths.push(path);
            }
        }
        (!paths.is_empty()).then_some(paths)
    }

    /// Open a native Windows `IFileOpenDialog` in folder-picker mode (`FOS_PICKFOLDERS`) owned by
    /// `owner_hwnd` (or the latest live window when `None`) on a dedicated STA thread.
    pub fn open_folder_dialog_for_owner(
        owner_hwnd: Option<isize>,
    ) -> async_channel::Receiver<Option<PathBuf>> {
        let (tx, rx) = async_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("miref-folder-open".into())
            .spawn(move || {
                let owner = resolve_owner_hwnd(owner_hwnd);
                let result = run_folder_dialog(owner);
                let _ = tx.try_send(result);
            });
        if let Err(err) = spawned {
            eprintln!("miref: failed to spawn folder dialog thread: {err}");
        }
        rx
    }

    /// Open a native Windows `IFileOpenDialog` in folder-picker mode (`FOS_PICKFOLDERS`) on a dedicated STA thread.
    pub fn open_folder_dialog() -> async_channel::Receiver<Option<PathBuf>> {
        open_folder_dialog_for_owner(None)
    }

    fn run_folder_dialog(owner: Option<HWND>) -> Option<PathBuf> {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED)?;
        let dialog: IFileOpenDialog =
            match unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) } {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("miref: CoCreateInstance(FileOpenDialog) failed: {err}");
                    return None;
                }
            };
        let options = FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if let Err(err) = unsafe { dialog.SetOptions(options) } {
            eprintln!("miref: IFileOpenDialog::SetOptions failed: {err}");
        }
        if let Err(err) = unsafe { dialog.Show(owner) } {
            if err.code() != HRESULT::from_win32(ERROR_CANCELLED.0) {
                eprintln!("miref: IFileOpenDialog::Show failed: {err}");
            }
            return None;
        }
        let item = match unsafe { dialog.GetResult() } {
            Ok(i) => i,
            Err(err) => {
                eprintln!("miref: IFileOpenDialog::GetResult failed: {err}");
                return None;
            }
        };
        shell_item_path(&item)
    }

    /// Open a native Windows `IFileSaveDialog` owned by `owner_hwnd` (or the latest live window
    /// when `None`) with initial folder, suggested filename, and matching default extension filter.
    pub fn save_file_dialog_for_owner(
        owner_hwnd: Option<isize>,
        dir: &Path,
        suggested_name: &str,
    ) -> async_channel::Receiver<Option<PathBuf>> {
        let (tx, rx) = async_channel::bounded(1);
        let dir = dir.to_path_buf();
        let suggested_name = suggested_name.to_owned();
        let spawned = std::thread::Builder::new()
            .name("miref-file-save".into())
            .spawn(move || {
                let owner = resolve_owner_hwnd(owner_hwnd);
                let result = run_save_dialog(&dir, &suggested_name, owner);
                let _ = tx.try_send(result);
            });
        if let Err(err) = spawned {
            eprintln!("miref: failed to spawn save file dialog thread: {err}");
        }
        rx
    }

    /// Open a native Windows `IFileSaveDialog` with initial folder, suggested filename, and
    /// matching default extension filter on a dedicated STA thread.
    pub fn save_file_dialog(
        dir: &Path,
        suggested_name: &str,
    ) -> async_channel::Receiver<Option<PathBuf>> {
        save_file_dialog_for_owner(None, dir, suggested_name)
    }

    fn run_save_dialog(dir: &Path, suggested_name: &str, owner: Option<HWND>) -> Option<PathBuf> {
        let _com = ComGuard::init(COINIT_APARTMENTTHREADED)?;
        let dialog: IFileSaveDialog =
            match unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL) } {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("miref: CoCreateInstance(FileSaveDialog) failed: {err}");
                    return None;
                }
            };

        let options = FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if let Err(err) = unsafe { dialog.SetOptions(options) } {
            eprintln!("miref: IFileSaveDialog::SetOptions failed: {err}");
        }

        if let Ok(canon) = dir.canonicalize() {
            let dir_h = HSTRING::from(clean_windows_path(&canon));
            if let Ok(folder) =
                unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&dir_h, None) }
            {
                let _ = unsafe { dialog.SetFolder(&folder) };
            }
        }

        if !suggested_name.is_empty() {
            let _ = unsafe { dialog.SetFileName(&HSTRING::from(suggested_name)) };
        }

        let ext = Path::new(suggested_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty());

        if let Some(ext) = ext {
            let ext_upper = ext.to_ascii_uppercase();
            let label = HSTRING::from(ref_core::i18n::trf("{ext} files", &[("ext", &ext_upper)]));
            let pattern = HSTRING::from(format!("*.{ext}"));
            let all_label = HSTRING::from(ref_core::i18n::tr("All files").as_ref());
            let all_pattern = HSTRING::from("*.*");
            let specs = [
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(label.as_ptr()),
                    pszSpec: PCWSTR(pattern.as_ptr()),
                },
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(all_label.as_ptr()),
                    pszSpec: PCWSTR(all_pattern.as_ptr()),
                },
            ];
            if unsafe { dialog.SetFileTypes(&specs) }.is_ok() {
                let _ = unsafe { dialog.SetFileTypeIndex(1) };
            }
            let _ = unsafe { dialog.SetDefaultExtension(&HSTRING::from(&ext)) };
        } else {
            let all_label = HSTRING::from(ref_core::i18n::tr("All files").as_ref());
            let all_pattern = HSTRING::from("*.*");
            let specs = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_label.as_ptr()),
                pszSpec: PCWSTR(all_pattern.as_ptr()),
            }];
            let _ = unsafe { dialog.SetFileTypes(&specs) };
        }

        if let Err(err) = unsafe { dialog.Show(owner) } {
            if err.code() != HRESULT::from_win32(ERROR_CANCELLED.0) {
                eprintln!("miref: IFileSaveDialog::Show failed: {err}");
            }
            return None;
        }

        let item = match unsafe { dialog.GetResult() } {
            Ok(i) => i,
            Err(err) => {
                eprintln!("miref: IFileSaveDialog::GetResult failed: {err}");
                return None;
            }
        };
        shell_item_path(&item)
    }

    fn shell_item_path(item: &IShellItem) -> Option<PathBuf> {
        let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
        let path = unsafe { pwstr.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(pwstr.0 as _)) };
        path.filter(|s| !s.is_empty()).map(PathBuf::from)
    }

    /// Open a web URL in the default Windows browser via `ShellExecuteW` on a COM-initialized thread.
    pub fn open_url(url: &str) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        let allowed = trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || trimmed
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || trimmed
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"));
        if !allowed {
            eprintln!("miref: refused to open unsupported URL scheme");
            return;
        }
        let url = trimmed.to_owned();
        let _ = std::thread::Builder::new()
            .name("miref-open-url".into())
            .spawn(move || {
                let _com = ComGuard::init(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                let target = HSTRING::from(&url);
                let ret = unsafe {
                    ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWNORMAL)
                };
                if ret.0 as isize <= 32 {
                    eprintln!(
                        "miref: ShellExecuteW(open, {url}) failed (code {:?}): {}",
                        ret.0,
                        std::io::Error::last_os_error()
                    );
                }
            });
    }

    /// Reveal `path` in Windows Explorer (`SHOpenFolderAndSelectItems`, falling back to `explorer /select,`).
    pub fn reveal_path(path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let target = path.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("miref-reveal".into())
            .spawn(move || {
                let _com = ComGuard::init(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                let resolved = target.canonicalize().unwrap_or(target);
                let clean = clean_windows_path(&resolved);
                let wide = HSTRING::from(&clean);
                let pidl = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
                if !pidl.is_null() {
                    let res = unsafe { SHOpenFolderAndSelectItems(pidl, None, 0) };
                    unsafe { ILFree(Some(pidl)) };
                    if res.is_ok() {
                        return;
                    }
                    eprintln!(
                        "miref: SHOpenFolderAndSelectItems({clean}) failed: {res:?}; falling back to explorer.exe"
                    );
                }
                let arg = format!("/select,{clean}");
                if let Err(err) = Command::new("explorer.exe").arg(&arg).spawn() {
                    eprintln!("miref: explorer.exe {arg} failed: {err}");
                }
            });
    }
}

#[cfg(target_os = "windows")]
pub use imp::*;

#[cfg(test)]
mod tests {
    use super::resolve_dialog_owner;

    #[test]
    fn resolve_dialog_owner_prefers_live_explicit_and_falls_back_cleanly() {
        // Explicit live owner wins over fallback.
        assert_eq!(resolve_dialog_owner(Some(0xA), || Some(0xB), |_| true), Some(0xA));
        // Dead explicit owner returns None (never hijacks another window or passes dead HWND).
        assert_eq!(resolve_dialog_owner(Some(0xA), || Some(0xB), |h| h == 0xB), None);
        // Zero explicit owner returns None.
        assert_eq!(resolve_dialog_owner(Some(0), || Some(0xB), |_| true), None);
        // No explicit owner uses fallback if alive.
        assert_eq!(resolve_dialog_owner(None, || Some(0xB), |h| h == 0xB), Some(0xB));
        assert_eq!(resolve_dialog_owner(None, || Some(0xA), |h| h == 0xB), None);
        assert_eq!(resolve_dialog_owner(None, || None, |_| true), None);
    }
}
