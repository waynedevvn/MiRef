//! Per-user Windows file association, `miref://` URL protocol and Explorer thumbnail handler
//! registration (`HKCU\Software\Classes`). Explorer file and link activations are handed to the
//! running instance by [`super::activation`]'s SID/config-root scoped named pipe; the registry
//! entries registered here are what starts that secondary process in the first place.
use super::super::win_helpers::{
    PROGID_BOARD, RegOp, THUMB_CLSID, THUMB_SHELLEX_IID, plan_pur_assoc_ops,
    should_write_unowned_reg_value,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows_core::PCWSTR;

const THUMB_DLL_NAME: &str = "miref_thumbs_win.dll";

/// Register `.mir` associations, the `miref://` URL protocol and the Explorer thumbnail provider
/// for the current exe. Skips registration during headless/dev/screenshot runs (`--*` args or
/// `MIREF_SCREEN`/`MIREF_CHECK_SIZE`/`MIREF_GALLERY`) using the same gate as the warm handoff.
pub fn register_if_normal_launch() {
    if !super::activation::handoff_enabled_from_process() {
        return;
    }
    if let Err(err) = register_current_exe() {
        eprintln!("miref: Windows association registration skipped: {err}");
    }
}

fn register_current_exe() -> std::io::Result<()> {
    let exe_path = std::env::current_exe()?;
    let exe_raw = exe_path.to_string_lossy();
    let exe = exe_raw.strip_prefix(r"\\?\").unwrap_or(&exe_raw);
    if exe.is_empty() || exe.contains('"') {
        return Err(std::io::Error::other("exe path cannot be quoted for the shell"));
    }
    let dll = exe_path
        .parent()
        .map(|p| p.join(THUMB_DLL_NAME))
        .filter(|p| p.is_file())
        .map(|p| {
            let s = p.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
        });

    let mut changed = false;
    let icon = format!("\"{exe}\",0");
    let cmd = format!("\"{exe}\" \"%1\"");

    put_sz(r"Software\Classes\MiRef.Board", "", "MiRef Board", &mut changed)?;
    put_sz(r"Software\Classes\MiRef.Board\DefaultIcon", "", &icon, &mut changed)?;
    put_sz(r"Software\Classes\MiRef.Board\shell\open\command", "", &cmd, &mut changed)?;
    put_sz(r"Software\Classes\.mir", "", PROGID_BOARD, &mut changed)?;
    // Keep PureRef (or another user's choice) as the default handler, while making MiRef
    // available from Explorer's "Open with" menu for every PureRef board.
    put_sz(
        r"Software\Classes\.pur\OpenWithProgids",
        PROGID_BOARD,
        "",
        &mut changed,
    )?;
    remove_stale_extensions(&mut changed);
    // `miref://board/<id>` links open a secondary MiRef, which forwards to the running instance.
    register_url_protocol(&icon, &cmd, &mut changed)?;

    if let Some(dll_path) = dll {
        put_sz(
            &format!(r"Software\Classes\CLSID\{THUMB_CLSID}"),
            "",
            "MiRef Thumbnail Provider",
            &mut changed,
        )?;
        let inproc = format!(r"Software\Classes\CLSID\{THUMB_CLSID}\InprocServer32");
        put_sz(&inproc, "", &dll_path, &mut changed)?;
        put_sz(&inproc, "ThreadingModel", "Apartment", &mut changed)?;
        for key in [".mir", PROGID_BOARD] {
            put_sz(
                &format!(r"Software\Classes\{key}\ShellEx\{THUMB_SHELLEX_IID}"),
                "",
                THUMB_CLSID,
                &mut changed,
            )?;
        }
    }

    if changed {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }
    Ok(())
}

/// Apply the Settings ▸ System `.pur` file association (`#170`) and Explorer `.pur` thumbnail
/// handler (`#171`) toggles under `HKCU\Software\Classes`. Never overwrites or removes another
/// app's `.pur` handler when toggling off.
pub fn sync_pur_assoc(file_assoc: bool, thumbnails: bool) -> std::io::Result<()> {
    let exe_path = std::env::current_exe()?;
    let exe_raw = exe_path.to_string_lossy();
    let exe = exe_raw.strip_prefix(r"\\?\").unwrap_or(&exe_raw);
    if exe.is_empty() || exe.contains('"') {
        return Err(std::io::Error::other("exe path cannot be quoted for the shell"));
    }
    let dll = exe_path
        .parent()
        .map(|p| p.join(THUMB_DLL_NAME))
        .filter(|p| p.is_file())
        .map(|p| {
            let s = p.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
        });

    let mut changed = false;
    if file_assoc {
        let icon = format!("\"{exe}\",0");
        let cmd = format!("\"{exe}\" \"%1\"");
        put_sz(r"Software\Classes\MiRef.Board", "", "MiRef Board", &mut changed)?;
        put_sz(r"Software\Classes\MiRef.Board\DefaultIcon", "", &icon, &mut changed)?;
        put_sz(r"Software\Classes\MiRef.Board\shell\open\command", "", &cmd, &mut changed)?;
    }

    for op in plan_pur_assoc_ops(file_assoc, thumbnails, dll.as_deref()) {
        match op {
            RegOp::SetSz { subkey, name, value } => put_sz(&subkey, &name, &value, &mut changed)?,
            RegOp::SetSzIfUnowned { subkey, name, value } => {
                put_sz_if_unowned(&subkey, &name, &value, &mut changed)?;
            }
            RegOp::DeleteValueIfEquals { subkey, name, expected } => {
                delete_value_if_equals(&subkey, &name, &expected, &mut changed)?;
            }
            RegOp::DeleteKeyIfDefaultEquals { subkey, expected } => {
                delete_key_if_default_equals(&subkey, &expected, &mut changed);
            }
        }
    }

    if changed {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }
    Ok(())
}

fn read_existing_sz(root: HKEY, subkey: &str, name: &str) -> Option<String> {
    let subkey_w = wide(subkey);
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return None;
    }
    let name_w = wide(name);
    let name_ptr = if name.is_empty() { PCWSTR::null() } else { PCWSTR(name_w.as_ptr()) };
    let val = read_sz(hkey, name_ptr);
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    val
}

/// Write `value` under `HKCU\<subkey>` only when neither `HKCU` nor `HKEY_CLASSES_ROOT` already
/// holds a different application's value (so another app such as PureRef is never overwritten).
fn put_sz_if_unowned(
    subkey: &str,
    name: &str,
    value: &str,
    changed: &mut bool,
) -> std::io::Result<()> {
    let hkcu_existing = read_existing_sz(HKEY_CURRENT_USER, subkey, name);
    if !should_write_unowned_reg_value(hkcu_existing.as_deref(), value) {
        return Ok(());
    }
    if let Some(classes_rel) = subkey
        .strip_prefix(r"Software\Classes\")
        .or_else(|| subkey.strip_prefix(r"SOFTWARE\Classes\"))
    {
        let hkcr_existing = read_existing_sz(HKEY_CLASSES_ROOT, classes_rel, name);
        if !should_write_unowned_reg_value(hkcr_existing.as_deref(), value) {
            return Ok(());
        }
    }
    put_sz(subkey, name, value, changed)
}

fn delete_value_if_equals(
    subkey: &str,
    name: &str,
    expected: &str,
    changed: &mut bool,
) -> std::io::Result<()> {
    let subkey_w = wide(subkey);
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return Ok(());
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
    let _guard = KeyGuard(hkey);

    let name_w = wide(name);
    let name_ptr = if name.is_empty() { PCWSTR::null() } else { PCWSTR(name_w.as_ptr()) };
    let matches = read_sz(hkey, name_ptr).is_some_and(|v| v.eq_ignore_ascii_case(expected));
    if matches {
        let status = unsafe { RegDeleteValueW(hkey, name_ptr) };
        if status.is_err() {
            return Err(std::io::Error::from_raw_os_error(status.0 as i32));
        }
        *changed = true;
    }
    Ok(())
}

fn delete_key_if_default_equals(subkey: &str, expected: &str, changed: &mut bool) {
    let subkey_w = wide(subkey);
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return;
    }
    let matches = read_sz(hkey, PCWSTR::null()).is_some_and(|v| v.eq_ignore_ascii_case(expected));
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if matches {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()));
        }
        *changed = true;
    }
}

/// Register the `miref://` URL protocol so Explorer link activations reach the warm handoff.
fn register_url_protocol(icon: &str, cmd: &str, changed: &mut bool) -> std::io::Result<()> {
    put_sz(r"Software\Classes\miref", "", "URL:MiRef board link", changed)?;
    put_sz(r"Software\Classes\miref", "URL Protocol", "", changed)?;
    put_sz(r"Software\Classes\miref\DefaultIcon", "", icon, changed)?;
    put_sz(r"Software\Classes\miref\shell\open\command", "", cmd, changed)?;
    Ok(())
}

/// Drop the `.miref`/`.miref2` keys an earlier build registered (only those still pointing at our ProgID).
fn remove_stale_extensions(changed: &mut bool) {
    for ext in [".miref", ".miref2"] {
        let subkey = format!(r"Software\Classes\{ext}");
        let subkey_w = wide(&subkey);
        let mut hkey = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()), Some(0), KEY_QUERY_VALUE, &mut hkey)
        };
        if opened.is_err() {
            continue;
        }
        let ours = read_sz(hkey, PCWSTR::null()).as_deref() == Some(PROGID_BOARD);
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if ours {
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()));
            }
            *changed = true;
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn put_sz(subkey: &str, name: &str, value: &str, changed: &mut bool) -> std::io::Result<()> {
    let subkey_w = wide(subkey);
    let name_w = wide(name);
    let name_ptr = if name.is_empty() { PCWSTR::null() } else { PCWSTR(name_w.as_ptr()) };

    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            Default::default(),
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(std::io::Error::from_raw_os_error(status.0 as i32));
    }

    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
    let _guard = KeyGuard(hkey);

    if read_sz(hkey, name_ptr).as_deref() == Some(value) {
        return Ok(());
    }

    let val_w = wide(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(val_w.as_ptr().cast::<u8>(), val_w.len() * std::mem::size_of::<u16>())
    };
    let set_status = unsafe { RegSetValueExW(hkey, name_ptr, Some(0), REG_SZ, Some(bytes)) };
    if set_status.is_err() {
        return Err(std::io::Error::from_raw_os_error(set_status.0 as i32));
    }
    *changed = true;
    Ok(())
}

fn read_sz(hkey: HKEY, name: PCWSTR) -> Option<String> {
    let mut ty = REG_VALUE_TYPE::default();
    let mut byte_len = 0u32;
    let st = unsafe { RegQueryValueExW(hkey, name, None, Some(&mut ty), None, Some(&mut byte_len)) };
    if st.is_err() || ty != REG_SZ || byte_len == 0 || byte_len % 2 != 0 {
        return None;
    }
    let mut buf = vec![0u16; (byte_len / 2) as usize];
    let st = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut byte_len),
        )
    };
    if st.is_err() {
        return None;
    }
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf16(&buf).ok()
}
