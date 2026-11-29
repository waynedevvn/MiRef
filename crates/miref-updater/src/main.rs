//! Small replacement helper; never links the GUI or networking stack.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]
mod replacement;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
#[path = "update_identity.rs"]
mod update_identity;

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!(
        "MiRefUpdater performs replacement only on Windows x86_64; filesystem tests are portable."
    );
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(error) = macos::run() {
        eprintln!("MiRef update failed: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        eprintln!("MiRef update failed: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{
        fs,
        path::PathBuf,
        process::Command,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            QueryFullProcessImageNameW, WaitForSingleObject,
        },
    };
    let mut args = std::env::args_os().skip(1);
    let mut fields = std::collections::HashMap::new();
    while let Some(flag) = args.next() {
        let flag = flag
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid flag"))?;
        ensure!(
            ["--pid", "--target", "--staged", "--version", "--token"].contains(&flag.as_str()),
            "unknown argument"
        );
        ensure!(
            fields
                .insert(flag, args.next().context("missing argument value")?)
                .is_none(),
            "duplicate argument"
        );
    }
    ensure!(
        fields.len() == 5,
        "expected pid, target, staged, version and token"
    );
    let pid: u32 = fields["--pid"].to_str().context("invalid PID")?.parse()?;
    ensure!(pid != 0 && pid != std::process::id(), "invalid parent PID");
    let token = fields["--token"].to_str().context("invalid token")?;
    ensure!(
        token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid handoff token"
    );
    let version = fields["--version"].to_str().context("invalid version")?;
    semver::Version::parse(version)?;
    let raw_target = PathBuf::from(&fields["--target"]);
    replacement::regular_file(&raw_target)?;
    let target = raw_target.canonicalize()?;
    ensure!(
        target.file_name().is_some_and(|n| n == "MiRef.exe"),
        "unexpected target filename"
    );
    let staged = PathBuf::from(&fields["--staged"]).canonicalize()?;
    ensure!(
        fs::read_to_string(staged.join("handoff.token"))? == token,
        "handoff token mismatch"
    );
    let executable = staged.join("MiRef.exe");
    replacement::regular_file(&executable)?;
    update_identity::verify_identity(&executable, version)?;
    let parent = target.parent().context("target has no parent")?;
    // Copy before touching the installation: data-directory staging can be on
    // a different volume. The actual two renames are always sibling renames.
    let candidate = parent.join(format!(".MiRef-new-{token}.exe"));
    let mut source = fs::File::open(&executable)?;
    let mut dest = fs::File::options()
        .write(true)
        .create_new(true)
        .open(&candidate)
        .context("installation folder is not writable; move MiRef to a user-writable folder")?;
    std::io::copy(&mut source, &mut dest)?;
    dest.sync_all()?;
    drop(dest);
    let outcome = (|| -> anyhow::Result<()> {
        // Hold an actual process handle, not repeated PID probes (PID reuse).
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        ensure!(!handle.is_null(), "could not open parent process");
        struct Process(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for Process {
            fn drop(&mut self) {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
        let process = Process(handle);
        let mut image = vec![0u16; 32768];
        let mut len = image.len() as u32;
        ensure!(
            unsafe { QueryFullProcessImageNameW(process.0, 0, image.as_mut_ptr(), &mut len) } != 0,
            "could not identify parent"
        );
        use std::os::windows::ffi::OsStringExt;
        let image =
            PathBuf::from(std::ffi::OsString::from_wide(&image[..len as usize])).canonicalize()?;
        ensure!(
            image == target,
            "parent process is not the target executable"
        );
        fs::write(staged.join("handoff.ready"), token)?;
        ensure!(
            unsafe { WaitForSingleObject(process.0, 60_000) } == WAIT_OBJECT_0,
            "parent did not exit; update cancelled"
        );
        let backup = parent.join("MiRef.previous.exe");
        if let Err(error) = replacement::replace_installation(&target, &candidate, &backup) {
            // The transition restores the original on a failed second rename.
            if target.is_file() {
                Command::new(&target)
                    .current_dir(parent)
                    .env("MIREF_UPDATE_ROLLED_BACK", "1")
                    .env("MIREF_UPDATE_CLEANUP", &staged)
                    .spawn()?;
            }
            return Err(error);
        }
        let health = (|| -> anyhow::Result<()> {
            let mut child = Command::new(&target)
                .current_dir(parent)
                .env_remove("MIREF_UPDATE_ROLLED_BACK")
                .env("MIREF_UPDATE_CLEANUP", &staged)
                .spawn()?;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                match child.try_wait() {
                    Ok(None) => {}
                    Ok(Some(_)) => anyhow::bail!("updated app exited during startup"),
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error.into());
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        })();
        if let Err(error) = health {
            replacement::rollback_installation(&target, &backup)?;
            Command::new(&target)
                .current_dir(parent)
                .env("MIREF_UPDATE_ROLLED_BACK", "1")
                .env("MIREF_UPDATE_CLEANUP", &staged)
                .spawn()?;
            return Err(error.context("update rolled back"));
        }
        // Best-effort update of the Explorer thumbnail handler DLL (Explorer may hold a lock on it).
        let staged_dll = staged.join("miref_thumbs_win.dll");
        if staged_dll.is_file() {
            let dll_dst = parent.join("miref_thumbs_win.dll");
            let dll_tmp = parent.join(format!(".miref_thumbs_win-{token}.dll"));
            if fs::copy(&staged_dll, &dll_tmp).is_ok() {
                if dll_dst.is_file() {
                    let _ = fs::rename(&dll_dst, parent.join("miref_thumbs_win.previous.dll"));
                }
                if fs::rename(&dll_tmp, &dll_dst).is_err() {
                    let _ = fs::remove_file(&dll_tmp);
                }
            }
        }
        Ok(())
    })();
    let _ = fs::remove_file(candidate);
    // Running helper cannot remove itself on Windows. The restarted app cleans
    // this unique directory after the helper exits.
    let _ = fs::remove_file(staged.join("MiRef.exe"));
    let _ = fs::remove_file(staged.join("miref_thumbs_win.dll"));
    outcome
}
