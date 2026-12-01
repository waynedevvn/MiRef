//! Shared macOS updater implementation.
// Also included by the legacy app, whose Cargo features do not include studio.
#![allow(unexpected_cfgs)]
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CString, OsString},
    fs::{self, OpenOptions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};

pub const EXPECTED_TEAM: &str = "5R3BP67QL8";
#[cfg(feature = "studio")]
pub const EXPECTED_BUNDLE: &str = "app.miref.studio";
#[cfg(not(feature = "studio"))]
pub const EXPECTED_BUNDLE: &str = "us.e18.miref";
#[cfg(feature = "studio")]
const EXECUTABLE: &str = "Contents/MacOS/miref-studio";
#[cfg(not(feature = "studio"))]
const EXECUTABLE: &str = "Contents/MacOS/MiRef";
const HELPER: &str = "Contents/Helpers/MiRefUpdater";
#[cfg(feature = "studio")]
const REQUIREMENT: &str = "=anchor apple generic and identifier \"app.miref.studio\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"5R3BP67QL8\"";
#[cfg(not(feature = "studio"))]
const REQUIREMENT: &str = "=anchor apple generic and identifier \"us.e18.miref\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"5R3BP67QL8\"";

fn ordinary(path: &Path, directory: bool) -> Result<()> {
    let m = fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    ensure!(
        !m.file_type().is_symlink() && if directory { m.is_dir() } else { m.is_file() },
        "not an ordinary {}: {}",
        if directory { "directory" } else { "file" },
        path.display()
    );
    Ok(())
}

fn checked(command: &mut Command) -> Result<std::process::Output> {
    let output = command
        .output()
        .context("run system verification command")?;
    ensure!(
        output.status.success(),
        "system verification failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

fn plist(path: &Path, key: &str) -> Result<String> {
    let output = checked(
        Command::new("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-", "--"])
            .arg(path.join("Contents/Info.plist")),
    )?;
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

/// Validate a Developer ID + Gatekeeper accepted bundle before trusting its code.
pub fn verify_bundle(path: &Path, version: Option<&str>, build: Option<u64>) -> Result<()> {
    ordinary(path, true)?;
    for dir in ["Contents", "Contents/MacOS", "Contents/Helpers"] {
        ordinary(&path.join(dir), true)?;
    }
    for file in ["Contents/Info.plist", EXECUTABLE, HELPER] {
        ordinary(&path.join(file), false)?;
    }
    ensure!(
        plist(path, "CFBundleIdentifier")? == EXPECTED_BUNDLE,
        "unexpected bundle identifier"
    );
    ensure!(
        plist(path, "CFBundleExecutable")?
            == if cfg!(feature = "studio") { "miref-studio" } else { "MiRef" },
        "unexpected bundle executable"
    );
    #[cfg(feature = "studio")]
    if let Some(version) = version {
        semver::Version::parse(version)?;
        ensure!(build.is_some(), "Studio bundle identity requires a build number");
    }
    #[cfg(not(feature = "studio"))]
    if let Some(version) = version {
        ensure!(
            plist(path, "CFBundleShortVersionString")? == version,
            "bundle version mismatch"
        );
    }
    if let Some(build) = build {
        ensure!(
            plist(path, "CFBundleVersion")? == build.to_string(),
            "bundle build mismatch"
        );
    }
    checked(
        Command::new("/usr/bin/codesign")
            .args([
                "--verify",
                "--deep",
                "--strict",
                "--all-architectures",
                "-R",
                REQUIREMENT,
            ])
            .arg(path),
    )?;
    // --deep verifies nested seals, but does not impose the outer requirement
    // on a separately signed helper. Require our Developer ID there as well.
    let helper_requirement = format!(
        "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{EXPECTED_TEAM}\""
    );
    checked(
        Command::new("/usr/bin/codesign")
            .args([
                "--verify",
                "--strict",
                "--all-architectures",
                "-R",
                &helper_requirement,
            ])
            .arg(path.join(HELPER)),
    )?;
    let assessment = checked(
        Command::new("/usr/sbin/spctl")
            .env("LC_ALL", "C")
            .args(["--assess", "--type", "execute", "--verbose=4"])
            .arg(path),
    )?;
    ensure!(
        String::from_utf8_lossy(&assessment.stderr)
            .lines()
            .any(|line| line.trim() == "source=Notarized Developer ID"),
        "Gatekeeper did not confirm notarization"
    );
    Ok(())
}

fn valid_token(token: &str) -> Result<()> {
    ensure!(
        token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid handoff token"
    );
    Ok(())
}

fn private_stage(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "stage must be absolute");
    ordinary(path, true)?;
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "stage is not private to current user"
    );
    Ok(())
}

fn read_token(path: &Path, token: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.len() == 64 && m.uid() == unsafe { libc::geteuid() },
        "invalid token file"
    );
    use std::io::Read;
    let mut value = String::new();
    file.take(65).read_to_string(&mut value)?;
    ensure!(value == token, "handoff token mismatch");
    Ok(())
}

fn write_receipt(stage: &Path, name: &str, token: &str) -> Result<()> {
    let temporary = stage.join(format!(".{name}.writing"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let outcome = (|| -> Result<()> {
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        let from = CString::new(temporary.as_os_str().as_bytes())?;
        let to = CString::new(stage.join(name).as_os_str().as_bytes())?;
        ensure!(
            unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0,
            "publish receipt failed: {}",
            std::io::Error::last_os_error()
        );
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    outcome
}

fn health_at(stage: &Path, token: &str) -> Result<()> {
    valid_token(token)?;
    private_stage(stage)?;
    read_token(&stage.join("handoff.token"), token)?;
    // Idempotent across multiple rendered frames; never overwrite an alien receipt.
    match fs::symlink_metadata(stage.join("health.ready")) {
        Ok(_) => read_token(&stage.join("health.ready"), token),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            write_receipt(stage, "health.ready", token)
        }
        Err(e) => Err(e.into()),
    }
}

/// Called by the UI only after several frames have rendered successfully.
pub fn report_health() -> Result<()> {
    match (
        std::env::var_os("MIREF_UPDATE_HEALTH_DIR"),
        std::env::var_os("MIREF_UPDATE_TOKEN"),
    ) {
        (None, None) => Ok(()),
        (Some(dir), Some(token)) => health_at(
            Path::new(&dir),
            token.to_str().context("non-UTF8 health token")?,
        ),
        _ => anyhow::bail!("incomplete update health environment"),
    }
}

struct Args {
    pid: i32,
    target: PathBuf,
    stage: PathBuf,
    version: String,
    build: u64,
    token: String,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut args = args.into_iter();
        let mut fields = std::collections::HashMap::new();
        while let Some(flag) = args.next() {
            let flag = flag
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid flag"))?;
            ensure!(
                [
                    "--pid",
                    "--target",
                    "--staged",
                    "--version",
                    "--build",
                    "--token"
                ]
                .contains(&flag.as_str()),
                "unknown flag"
            );
            ensure!(
                fields
                    .insert(flag, args.next().context("missing flag value")?)
                    .is_none(),
                "duplicate flag"
            );
        }
        ensure!(
            fields.len() == 6,
            "expected pid, target, staged, version, build, token"
        );
        let text =
            |key: &str| -> Result<&str> { fields[key].to_str().context("non-UTF8 argument") };
        let pid = text("--pid")?.parse::<i32>()?;
        ensure!(
            pid > 1 && pid as u32 != std::process::id(),
            "invalid parent PID"
        );
        let token = text("--token")?.to_owned();
        valid_token(&token)?;
        let version = text("--version")?.to_owned();
        ensure!(
            !version.is_empty()
                && version.len() <= if cfg!(feature = "studio") { 64 * 1024 } else { 64 }
                && version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b)),
            "invalid version"
        );
        let build = text("--build")?.parse::<u64>()?;
        #[cfg(feature = "studio")]
        ensure!(build > 0, "Studio build must be positive");
        let target = PathBuf::from(&fields["--target"]);
        let stage = PathBuf::from(&fields["--staged"]);
        ensure!(
            target.is_absolute() && target.extension().is_some_and(|s| s == "app"),
            "target must be an absolute .app path"
        );
        ensure!(stage.is_absolute(), "stage must be absolute");
        Ok(Self {
            pid,
            target,
            stage,
            version,
            build,
            token,
        })
    }
}

struct ParentExit(OwnedFd);

impl ParentExit {
    fn watch(pid: i32, expected: &Path) -> Result<Self> {
        let fd = unsafe { libc::kqueue() };
        ensure!(
            fd >= 0,
            "could not create process watch: {}",
            std::io::Error::last_os_error()
        );
        let watch = Self(unsafe { OwnedFd::from_raw_fd(fd) });
        let event = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        ensure!(
            unsafe { libc::kevent(fd, &event, 1, std::ptr::null_mut(), 0, std::ptr::null()) } == 0,
            "could not watch parent: {}",
            std::io::Error::last_os_error()
        );
        // Register before identifying: a process exiting during this check cannot
        // be mistaken for a later process reusing the same PID.
        let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let len =
            unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        ensure!(len > 0, "could not identify parent process");
        let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
        let image = Path::new(std::ffi::OsStr::from_bytes(&buffer[..end])).canonicalize()?;
        ensure!(
            image == expected.canonicalize()?,
            "parent is not the installed MiRef executable"
        );
        // An already-delivered NOTE_EXIT means identity may have been reused.
        ensure!(
            !watch.exited(Duration::ZERO)?,
            "parent exited before handoff"
        );
        Ok(watch)
    }

    fn exited(&self, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let time = libc::timespec {
                tv_sec: remaining.as_secs() as _,
                tv_nsec: remaining.subsec_nanos() as _,
            };
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            let n = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut event,
                    1,
                    &time,
                )
            };
            if n < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            ensure!(
                n == 0 || event.flags & libc::EV_ERROR == 0,
                "parent watch failed"
            );
            return Ok(n == 1 && event.fflags & libc::NOTE_EXIT != 0);
        }
    }
}

fn swap(a: &Path, b: &Path) -> Result<()> {
    ordinary(a, true)?;
    ordinary(b, true)?;
    ensure!(
        a != b && a.parent() == b.parent(),
        "swap paths must be distinct siblings"
    );
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    ensure!(
        unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0,
        "atomic app swap failed (no elevation attempted): {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn publish_backup(previous: &Path, backup: &Path) -> Result<()> {
    let from = CString::new(previous.as_os_str().as_bytes())?;
    let to = CString::new(backup.as_os_str().as_bytes())?;
    ensure!(
        unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0,
        "exclusive backup rename failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn launch(target: &Path, stage: Option<(&Path, &str)>, rolled_back: bool) -> Result<Child> {
    let mut command = Command::new(target.join(EXECUTABLE));
    command
        .current_dir(target.parent().context("no target parent")?)
        .env_remove("MIREF_UPDATE_HEALTH_DIR")
        .env_remove("MIREF_UPDATE_TOKEN")
        .env_remove("MIREF_UPDATE_CLEANUP")
        .env_remove("MIREF_UPDATE_ROLLED_BACK");
    if let Some((stage, token)) = stage {
        command
            .env("MIREF_UPDATE_HEALTH_DIR", stage)
            .env("MIREF_UPDATE_TOKEN", token);
    }
    if rolled_back {
        command.env("MIREF_UPDATE_ROLLED_BACK", "1");
    }
    command.spawn().context("launch MiRef directly")
}

fn await_health(
    child: &mut Child,
    stage: &Path,
    token: &str,
    timeout: Duration,
    stability: Duration,
) -> Result<()> {
    let start = Instant::now();
    let mut received = None;
    while start.elapsed() < timeout {
        ensure!(
            child.try_wait()?.is_none(),
            "updated app exited during startup"
        );
        if fs::symlink_metadata(stage.join("health.ready")).is_ok() {
            read_token(&stage.join("health.ready"), token)?;
            let first = received.get_or_insert_with(Instant::now);
            if first.elapsed() >= stability {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("updated app did not confirm stable UI health in time")
}

/// Native helper entry. Preparation and all trust checks precede handoff.ready.
pub fn run() -> Result<()> {
    let args = Args::parse(std::env::args_os().skip(1))?;
    private_stage(&args.stage)?;
    let stage = args.stage.canonicalize()?;
    read_token(&stage.join("handoff.token"), &args.token)?;
    let staged_app = stage.join("MiRef.app");
    verify_bundle(&staged_app, Some(&args.version), Some(args.build))?;
    ensure!(
        std::env::current_exe()?.canonicalize()? == staged_app.join(HELPER).canonicalize()?,
        "helper must run from staged bundle"
    );
    // Never recursively clean an arbitrary caller-provided directory.
    for entry in fs::read_dir(&stage)? {
        let entry = entry?;
        let name = entry.file_name();
        ensure!(
            name == "MiRef.app"
                || name == "handoff.token"
                || name == "release.version"
                || name == "release.build",
            "unexpected staging contents"
        );
        if name != "MiRef.app" {
            ordinary(&entry.path(), false)?;
        }
    }
    ensure!(
        !args.target.starts_with(&stage) && !stage.starts_with(&args.target),
        "overlapping stage and installation"
    );
    let from = bundle_version(&args.target);
    let outcome = run_validated(&args, &stage, &staged_app);
    let _ = fs::remove_dir_all(&stage);
    log_outcome(&from, &args.version, &outcome);
    outcome
}

/// Read `CFBundleShortVersionString` from a bundle's `Info.plist`, falling back to `"?"`.
fn bundle_version(bundle: &Path) -> String {
    plist(bundle, "CFBundleShortVersionString").unwrap_or_else(|_| "?".into())
}

/// One log line per update attempt: `<utc time> <from> -> <to> <success | rolled back | failed>[: error chain]`.
fn outcome_line(now: u64, from: &str, to: &str, outcome: &Result<()>) -> String {
    let (days, secs) = ((now / 86_400) as i64, now % 86_400);
    // Civil-from-days (Howard Hinnant), UTC.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let stamp = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    );
    let result = match outcome {
        Ok(()) => "success".to_string(),
        Err(error) => {
            let chain = format!("{error:#}").replace('\n', " ");
            let kind = if chain.contains("update rolled back") { "rolled back" } else { "failed" };
            format!("{kind}: {chain}")
        }
    };
    format!("{stamp} {from} -> {to} {result}")
}

/// Append the outcome to `~/Library/Logs/MiRef/updater.log`; logging never affects the update.
fn log_outcome(from: &str, to: &str, outcome: &Result<()>) {
    let _ = (|| -> std::io::Result<()> {
        let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("no HOME"))?;
        let dir = PathBuf::from(home).join("Library/Logs/MiRef");
        fs::create_dir_all(&dir)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join("updater.log"))?;
        writeln!(file, "{}", outcome_line(now, from, to, outcome))
    })();
}

fn run_validated(args: &Args, stage: &Path, staged_app: &Path) -> Result<()> {
    verify_bundle(&args.target, None, None)?;
    let target = args.target.canonicalize()?;
    let parent = target.parent().context("target has no parent")?;
    ensure!(
        !stage.starts_with(&target) && !target.starts_with(stage),
        "overlapping installation and stage"
    );
    let watch = ParentExit::watch(args.pid, &target.join(EXECUTABLE))?;
    let candidate = parent.join(format!(".MiRef-new-{}.app", args.token));
    let backup = parent.join(".MiRef.previous.app");
    ensure!(
        target != backup && target != candidate,
        "unexpected target path"
    );
    // Reserve our path exclusively before ditto; never merge into an existing app.
    fs::create_dir(&candidate).context(
        "installation folder is not writable, or candidate exists; no elevation attempted",
    )?;
    let mut previous_at_candidate = false;
    let mut parent_exited = false;
    let mut relaunched = false;
    let outcome = (|| -> Result<()> {
        checked(
            Command::new("/usr/bin/ditto")
                .arg(staged_app)
                .arg(&candidate),
        )?;
        verify_bundle(&candidate, Some(&args.version), Some(args.build))?;
        if fs::symlink_metadata(&backup).is_ok() {
            verify_bundle(&backup, None, None)?;
        }
        write_receipt(stage, "handoff.ready", &args.token)?;
        ensure!(
            watch.exited(Duration::from_secs(60))?,
            "parent did not exit; installation unchanged"
        );
        parent_exited = true;
        // Recheck after handoff; never remove an unrecognized backup or install.
        verify_bundle(&target, None, None)?;
        verify_bundle(&candidate, Some(&args.version), Some(args.build))?;
        if fs::symlink_metadata(&backup).is_ok() {
            verify_bundle(&backup, None, None)?;
            fs::remove_dir_all(&backup)?;
        }
        swap(&target, &candidate)?;
        previous_at_candidate = true;
        // candidate now holds the previous, still usable, bundle. Keep it until
        // health succeeds so every startup failure can swap back atomically.
        let health = match launch(&target, Some((stage, &args.token)), false) {
            Ok(mut child) => {
                let result = await_health(
                    &mut child,
                    stage,
                    &args.token,
                    Duration::from_secs(30),
                    Duration::from_secs(3),
                );
                if result.is_err() {
                    // Failure to stop/reap aborts rollback, retaining the previous
                    // app instead of swapping files beneath a live process.
                    if child.try_wait()?.is_none() {
                        child.kill()?;
                    }
                    child.wait()?;
                }
                result
            }
            Err(error) => Err(error),
        };
        if let Err(error) = health {
            // If rollback itself fails, retain candidate as a recovery bundle.
            swap(&target, &candidate)
                .context("rollback failed; previous app retained at candidate path")?;
            previous_at_candidate = false;
            launch(&target, None, true)?;
            relaunched = true;
            return Err(error.context("update rolled back"));
        }
        publish_backup(&candidate, &backup)
            .context("updated app is healthy; previous app retained at candidate path")?;
        Ok(())
    })();
    // State, not version equality, determines ownership: reinstalling the same
    // version must not erase a usable previous app after a failed rollback.
    if !previous_at_candidate {
        let _ = fs::remove_dir_all(&candidate);
    }
    if outcome.is_err() && parent_exited && !previous_at_candidate && !relaunched {
        let _ = launch(&target, None, true);
    }
    outcome
}

#[cfg(test)]
mod tests {
    #[test]
    fn outcome_line_names_versions_and_rollback() {
        // 2026-11-30T12:34:56Z
        let now = 1_796_042_096;
        assert_eq!(
            outcome_line(now, "0.9.20", "0.9.25", &Ok(())),
            "2026-11-30T12:34:56Z 0.9.20 -> 0.9.25 success"
        );
        let rolled: Result<()> = Err(anyhow::anyhow!("did not confirm").context("update rolled back"));
        assert_eq!(
            outcome_line(now, "a", "b", &rolled),
            "2026-11-30T12:34:56Z a -> b rolled back: update rolled back: did not confirm"
        );
        let failed: Result<()> = Err(anyhow::anyhow!("not writable"));
        assert!(outcome_line(now, "a", "b", &failed).ends_with("failed: not writable"));
    }

    #[test]
    fn bundle_version_reads_plist_or_falls_back() {
        let d = stage();
        let app = fake_bundle(d.path(), EXPECTED_BUNDLE);
        assert_eq!(bundle_version(&app), "1.2.3");
        assert_eq!(bundle_version(&d.path().join("missing.app")), "?");
    }

    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn stage() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn token() -> String {
        "ab".repeat(32)
    }

    fn fake_bundle(root: &Path, id: &str) -> PathBuf {
        let executable = if cfg!(feature = "studio") { "miref-studio" } else { "MiRef" };
        let app = root.join("MiRef.app");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(app.join("Contents/Helpers")).unwrap();
        fs::write(app.join(EXECUTABLE), b"not code").unwrap();
        fs::write(app.join(HELPER), b"not code").unwrap();
        fs::write(app.join("Contents/Info.plist"), format!(r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleExecutable</key><string>{executable}</string><key>CFBundleShortVersionString</key><string>1.2.3</string><key>CFBundleVersion</key><string>42</string></dict></plist>"#)).unwrap();
        app
    }

    #[test]
    fn product_identity_contract() {
        assert_eq!(EXPECTED_TEAM, "5R3BP67QL8");
        assert_eq!(HELPER, "Contents/Helpers/MiRefUpdater");
        if cfg!(feature = "studio") {
            assert_eq!(EXPECTED_BUNDLE, "app.miref.studio");
            assert_eq!(EXECUTABLE, "Contents/MacOS/miref-studio");
        } else {
            assert_eq!(EXPECTED_BUNDLE, "us.e18.miref");
            assert_eq!(EXECUTABLE, "Contents/MacOS/MiRef");
        }
        assert!(REQUIREMENT.contains(&format!("identifier \"{EXPECTED_BUNDLE}\"")));
        assert!(REQUIREMENT.contains(EXPECTED_TEAM));
    }

    #[test]
    fn identity_checks_real_plist_and_rejects_unsigned_code() {
        let d = stage();
        let app = fake_bundle(d.path(), "other.bundle");
        assert!(
            verify_bundle(&app, None, None)
                .unwrap_err()
                .to_string()
                .contains("identifier")
        );
        fs::remove_dir_all(&app).unwrap();
        let app = fake_bundle(d.path(), EXPECTED_BUNDLE);
        #[cfg(not(feature = "studio"))]
        assert!(
            verify_bundle(&app, Some("9.9.9"), None)
                .unwrap_err()
                .to_string()
                .contains("version mismatch")
        );
        #[cfg(feature = "studio")]
        assert!(verify_bundle(&app, Some("0.2.0-beta.3"), Some(42)).unwrap_err().to_string().contains("verification failed"));
        assert!(
            verify_bundle(&app, None, Some(43))
                .unwrap_err()
                .to_string()
                .contains("build mismatch")
        );
        assert!(
            verify_bundle(&app, Some("1.2.3"), Some(42))
                .unwrap_err()
                .to_string()
                .contains("verification failed")
        );
    }

    #[test]
    fn real_adhoc_signature_is_not_a_developer_id() {
        let d = stage();
        let app = fake_bundle(d.path(), EXPECTED_BUNDLE);
        fs::copy("/usr/bin/true", app.join(EXECUTABLE)).unwrap();
        fs::copy("/usr/bin/true", app.join(HELPER)).unwrap();
        // Ad-hoc signing uses no keychain identity and never touches installed apps.
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--deep", "--sign", "-"])
                .arg(&app),
        )
        .unwrap();
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&app),
        )
        .unwrap();
        assert!(verify_bundle(&app, Some("1.2.3"), Some(42)).is_err());
    }

    #[test]
    fn health_receipt_requires_private_stage_and_matching_token_and_is_idempotent() {
        let d = stage();
        fs::write(d.path().join("handoff.token"), token()).unwrap();
        assert!(health_at(d.path(), &"cd".repeat(32)).is_err());
        assert!(!d.path().join("health.ready").exists());
        health_at(d.path(), &token()).unwrap();
        health_at(d.path(), &token()).unwrap();
        assert_eq!(
            fs::read_to_string(d.path().join("health.ready")).unwrap(),
            token()
        );
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(health_at(d.path(), &token()).is_err());
    }

    #[test]
    fn health_rejects_symlink_tokens_and_never_overwrites_alien_receipts() {
        let d = stage();
        let outside = d.path().join("outside");
        fs::write(&outside, token()).unwrap();
        std::os::unix::fs::symlink(&outside, d.path().join("handoff.token")).unwrap();
        assert!(health_at(d.path(), &token()).is_err());
        fs::remove_file(d.path().join("handoff.token")).unwrap();
        fs::write(d.path().join("handoff.token"), token()).unwrap();
        std::os::unix::fs::symlink(&outside, d.path().join("health.ready")).unwrap();
        assert!(health_at(d.path(), &token()).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), token());
    }

    #[test]
    fn receipt_publication_is_exclusive() {
        let d = stage();
        write_receipt(d.path(), "handoff.ready", &token()).unwrap();
        assert!(write_receipt(d.path(), "handoff.ready", &"cd".repeat(32)).is_err());
        assert_eq!(
            fs::read_to_string(d.path().join("handoff.ready")).unwrap(),
            token()
        );
        assert!(!d.path().join(".handoff.ready.writing").exists());
    }

    #[test]
    fn swap_and_rollback_preserve_siblings_and_reject_symlinks() {
        let d = stage();
        let target = d.path().join("MiRef.app");
        let candidate = d.path().join("candidate.app");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&candidate).unwrap();
        fs::write(target.join("value"), "old").unwrap();
        fs::write(candidate.join("value"), "new").unwrap();
        fs::write(d.path().join("board.miref"), "untouched").unwrap();
        swap(&target, &candidate).unwrap();
        assert_eq!(fs::read_to_string(target.join("value")).unwrap(), "new");
        assert_eq!(fs::read_to_string(candidate.join("value")).unwrap(), "old");
        swap(&target, &candidate).unwrap();
        assert_eq!(fs::read_to_string(target.join("value")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(d.path().join("board.miref")).unwrap(),
            "untouched"
        );
        let link = d.path().join("link.app");
        std::os::unix::fs::symlink(&candidate, &link).unwrap();
        assert!(swap(&target, &link).is_err());
        assert!(swap(&target, &target).is_err());
        assert!(swap(&target, &d.path().join("absent")).is_err());
        assert_eq!(fs::read_to_string(target.join("value")).unwrap(), "old");
    }

    #[test]
    fn atomic_swap_write_failure_keeps_installed_bundle() {
        let d = stage();
        let parent = d.path().join("readonly");
        fs::create_dir(&parent).unwrap();
        let target = parent.join("MiRef.app");
        let candidate = parent.join("candidate.app");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&candidate).unwrap();
        fs::write(target.join("value"), "old").unwrap();
        fs::write(candidate.join("value"), "new").unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
        let result = swap(&target, &candidate);
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(target.join("value")).unwrap(), "old");
        assert_eq!(fs::read_to_string(candidate.join("value")).unwrap(), "new");
    }

    #[test]
    fn backup_publication_never_replaces_unexpected_directory() {
        let d = stage();
        let previous = d.path().join("previous.app");
        let backup = d.path().join("backup.app");
        fs::create_dir(&previous).unwrap();
        fs::create_dir(&backup).unwrap();
        fs::write(previous.join("value"), "old").unwrap();
        assert!(publish_backup(&previous, &backup).is_err());
        assert_eq!(fs::read_to_string(previous.join("value")).unwrap(), "old");
        fs::remove_dir(&backup).unwrap();
        publish_backup(&previous, &backup).unwrap();
        assert_eq!(fs::read_to_string(backup.join("value")).unwrap(), "old");
    }

    fn arguments() -> Vec<OsString> {
        [
            "--pid",
            "2",
            "--target",
            "/unused/MiRef.app",
            "--staged",
            "/unused/stage",
            "--version",
            "1.2.3",
            "--build",
            "42",
            "--token",
            &token(),
        ]
        .into_iter()
        .map(OsString::from)
        .collect()
    }

    #[test]
    fn arguments_reject_unknown_duplicate_missing_bad_pid_token_build_and_paths() {
        assert!(Args::parse(arguments()).is_ok());
        let mut a = arguments();
        a.extend(["--unknown".into(), "x".into()]);
        assert!(Args::parse(a).is_err());
        let mut a = arguments();
        a.extend(["--pid".into(), "2".into()]);
        assert!(Args::parse(a).is_err());
        let mut a = arguments();
        a.pop();
        assert!(Args::parse(a).is_err());
        for (index, value) in [
            (1, "0"),
            (1, "-1"),
            (3, "relative.app"),
            (3, "/unused/MiRef.exe"),
            (5, "relative"),
            (7, ""),
            (9, "abc"),
            (11, "short"),
        ] {
            let mut a = arguments();
            a[index] = value.into();
            assert!(Args::parse(a).is_err(), "accepted {index}: {value}");
        }
    }

    #[test]
    fn process_watch_rejects_wrong_identity_and_observes_exit_without_pid_polling() {
        let d = stage();
        let mut child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
        assert!(ParentExit::watch(child.id() as i32, d.path()).is_err());
        let watch = ParentExit::watch(child.id() as i32, Path::new("/bin/sleep")).unwrap();
        assert!(!watch.exited(Duration::from_millis(5)).unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(watch.exited(Duration::from_secs(1)).unwrap());
    }

    #[test]
    fn health_wait_requires_receipt_live_child_and_stability() {
        let d = stage();
        let mut child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
        assert!(
            await_health(
                &mut child,
                d.path(),
                &token(),
                Duration::from_millis(110),
                Duration::ZERO
            )
            .is_err()
        );
        write_receipt(d.path(), "health.ready", &token()).unwrap();
        let start = Instant::now();
        await_health(
            &mut child,
            d.path(),
            &token(),
            Duration::from_secs(2),
            Duration::from_millis(150),
        )
        .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(150));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            await_health(
                &mut child,
                d.path(),
                &token(),
                Duration::from_secs(1),
                Duration::ZERO
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_unsigned_bundle_without_touching_it() {
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("MiRef.app");
        fs::create_dir(&app).unwrap();
        assert!(verify_bundle(&app, None, None).is_err());
        assert!(app.is_dir());
    }

    #[test]
    fn rejects_symlink_bundle() {
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("MiRef.app");
        fs::create_dir(&app).unwrap();
        let link = d.path().join("link.app");
        std::os::unix::fs::symlink(&app, &link).unwrap();
        assert!(verify_bundle(&link, None, None).is_err());
    }
}
