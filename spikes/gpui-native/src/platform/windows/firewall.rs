//! Windows Defender Firewall inbound rule check for MiRef's LAN sync socket.
//!
//! Reads the local firewall policy registry keys (no admin rights, no subprocesses) to detect
//! when Windows Firewall is enabled and no inbound UDP allow rule exists for the running exe.
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
};
use windows_core::{HSTRING, PCWSTR, PWSTR, w};

const PRIVATE_PROFILE_KEY: PCWSTR =
    w!(r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\StandardProfile");
const PUBLIC_PROFILE_KEY: PCWSTR =
    w!(r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\PublicProfile");
const LOCAL_RULES_KEY: PCWSTR =
    w!(r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules");
const POLICY_RULES_KEY: PCWSTR =
    w!(r"SOFTWARE\Policies\Microsoft\WindowsFirewall\FirewallRules");

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn open_hklm_read(subkey: PCWSTR) -> Option<RegKeyGuard> {
    let mut key = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, Some(0), KEY_READ, &mut key) };
    (status == ERROR_SUCCESS).then_some(RegKeyGuard(key))
}

fn read_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
    let key = open_hklm_read(subkey)?;
    let mut ty = REG_VALUE_TYPE::default();
    let mut data = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            value_name,
            None,
            Some(&mut ty),
            Some((&mut data as *mut u32).cast()),
            Some(&mut len),
        )
    };
    (status == ERROR_SUCCESS && ty == REG_DWORD).then_some(data)
}

fn firewall_enabled() -> bool {
    let private_on = read_dword(PRIVATE_PROFILE_KEY, w!("EnableFirewall"));
    let public_on = read_dword(PUBLIC_PROFILE_KEY, w!("EnableFirewall"));
    match (private_on, public_on) {
        (Some(0), Some(0)) => false,
        (Some(p), None) => p != 0,
        (None, Some(u)) => u != 0,
        _ => true,
    }
}

fn expand_env(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_owned();
    }
    let wide = HSTRING::from(raw);
    let needed = unsafe { ExpandEnvironmentStringsW(&wide, None) };
    if needed == 0 || needed > 32_768 {
        return raw.to_owned();
    }
    let mut buf = vec![0u16; needed as usize];
    let written = unsafe { ExpandEnvironmentStringsW(&wide, Some(&mut buf)) };
    if written == 0 {
        return raw.to_owned();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn normalize_exe_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    stripped.replace('/', r"\").to_ascii_lowercase()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RuleMatch {
    None,
    Allow,
    Block,
}

fn classify_rule(rule: &str, exe_norm: &str) -> RuleMatch {
    let mut action: Option<&str> = None;
    let mut active = false;
    let mut dir_in = false;
    let mut protocol: Option<&str> = None;
    let mut app: Option<&str> = None;

    for part in rule.split('|') {
        let Some((k, v)) = part.split_once('=') else { continue };
        if k.eq_ignore_ascii_case("Action") {
            action = Some(v);
        } else if k.eq_ignore_ascii_case("Active") {
            active = v.eq_ignore_ascii_case("TRUE");
        } else if k.eq_ignore_ascii_case("Dir") {
            dir_in = v.eq_ignore_ascii_case("In");
        } else if k.eq_ignore_ascii_case("Protocol") {
            protocol = Some(v);
        } else if k.eq_ignore_ascii_case("App") {
            app = Some(v);
        }
    }

    if !active || !dir_in {
        return RuleMatch::None;
    }
    // iroh QUIC and LAN beacon both use UDP (protocol 17); empty or "*" matches all protocols.
    if let Some(proto) = protocol
        && !proto.is_empty()
        && proto != "*"
        && proto != "17"
    {
        return RuleMatch::None;
    }
    let Some(app_raw) = app else {
        return RuleMatch::None;
    };
    let expanded = expand_env(app_raw);
    if normalize_exe_path(&expanded) != exe_norm {
        return RuleMatch::None;
    }
    match action {
        Some(a) if a.eq_ignore_ascii_case("Allow") => RuleMatch::Allow,
        Some(a) if a.eq_ignore_ascii_case("Block") => RuleMatch::Block,
        _ => RuleMatch::None,
    }
}

fn scan_rules_key(subkey: PCWSTR, exe_norm: &str) -> Option<(bool, bool)> {
    let key = open_hklm_read(subkey)?;
    let mut has_allow = false;
    let mut has_block = false;
    let mut index = 0u32;
    let mut name_buf = vec![0u16; 256];
    let mut data_buf = vec![0u8; 4096];

    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut ty = 0u32;
        let status = unsafe {
            RegEnumValueW(
                key.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status == ERROR_MORE_DATA {
            if (name_len as usize) + 1 > name_buf.len() {
                name_buf.resize((name_len as usize) + 1, 0);
            }
            if (data_len as usize) > data_buf.len() {
                data_buf.resize(data_len as usize, 0);
            }
            continue;
        }
        index += 1;
        if status != ERROR_SUCCESS || (ty != REG_SZ.0 && ty != REG_EXPAND_SZ.0) {
            continue;
        }
        let byte_len = (data_len as usize).min(data_buf.len());
        let units: Vec<u16> = data_buf[..byte_len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        let rule = String::from_utf16_lossy(&units);
        match classify_rule(&rule, exe_norm) {
            RuleMatch::Allow => has_allow = true,
            RuleMatch::Block => has_block = true,
            RuleMatch::None => {}
        }
    }
    Some((has_allow, has_block))
}

/// Return `true` when Windows Firewall is enabled and no active inbound UDP allow rule exists
/// for the current executable (or an active inbound block rule matches it).
pub fn is_lan_blocked() -> bool {
    if !firewall_enabled() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let canonical = exe.canonicalize().unwrap_or(exe);
    let exe_norm = normalize_exe_path(&canonical.to_string_lossy());

    let Some((local_allow, local_block)) = scan_rules_key(LOCAL_RULES_KEY, &exe_norm) else {
        eprintln!("miref: could not read Windows Firewall rules key; skipping firewall warning");
        return false;
    };
    let (policy_allow, policy_block) =
        scan_rules_key(POLICY_RULES_KEY, &exe_norm).unwrap_or((false, false));

    let blocked = local_block || policy_block || !(local_allow || policy_allow);
    if blocked {
        eprintln!(
            "miref: Windows Firewall has no active inbound UDP allow rule for {exe_norm} (block={})",
            local_block || policy_block
        );
    }
    blocked
}
