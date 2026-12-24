//! `-s <ini_or_json> -c "<cmd;args>" …` headless batch runner (`#176`).
//!
//! `MiRef -s portable.ini -c "load;a.pur" -c "pack" -c "exportScene;out.png;1920;1080" -c "exit"` runs on a
//! private temporary library (the user's library is never touched) through `Core` and the CPU exporter, and
//! exits `0`, or `1` at the first failed command with the reason on stderr. Commands (names are
//! case-insensitive, arguments split on `;`): `clearScene`, `load;<file>`, `save;<file.pur>`,
//! `exportScene;<file.png>[;<w>;<h>]`, `exportImages;<folder>`, `pack`, `exit`.
// Entry points are called from main.rs glue (see the v2-desktop-cli-ini-log Summary).
#![allow(dead_code)]

use ref_core::action::Action;
use ref_core::{Core, Effect, Event};
use std::path::{Path, PathBuf};

/// Parsed batch command line: optional settings file and the `-c` commands in order.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Batch {
    pub settings: Option<std::path::PathBuf>,
    pub commands: Vec<String>,
}

impl Batch {
    /// Whether the batch ends the process (`exit` among the commands): it then runs without any window.
    pub(crate) fn headless(&self) -> bool {
        self.commands.iter().any(|c| command_name(c) == "exit")
    }
}

fn command_name(command: &str) -> String {
    command.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// The `-s <path>` settings file in `args`, if any (also used for normal GUI launches).
pub(crate) fn settings_arg(args: &[String]) -> Option<PathBuf> {
    args.iter().position(|a| a == "-s").and_then(|i| args.get(i + 1)).map(PathBuf::from)
}

/// `args` without the `-s`/`-c` switches and their values (what file-open routing should see).
pub(crate) fn strip_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-s" || arg == "-c" {
            iter.next();
        } else {
            out.push(arg.clone());
        }
    }
    out
}

/// Result of classifying CLI batch switches (`-s`, `-c`) at process startup (`#176`).
#[derive(Debug, PartialEq)]
pub(crate) enum CliOutcome {
    /// Normal GUI launch (no `-c` commands, valid `-s` if present).
    Gui,
    /// Headless batch run (`-c … -c exit`).
    RunBatch(Batch),
    /// Invalid `-c` / `-s` usage (dangling flag or `-c` without `-c exit`): print to stderr and exit 1.
    Error(String),
}

/// Classify raw CLI arguments (without argv[0]) for `-s` and `-c` handling.
/// Rejects dangling `-s`/`-c` switches and non-`exit` `-c` batches instead of silently dropping them.
pub(crate) fn classify_args(args: &[String]) -> CliOutcome {
    let mut settings = None;
    let mut commands = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-s" => match args.get(i + 1) {
                Some(val) if !val.is_empty() && val != "-c" && val != "-s" => {
                    if settings.is_none() {
                        settings = Some(PathBuf::from(val));
                    }
                    i += 2;
                }
                _ => return CliOutcome::Error("missing settings file path after -s".into()),
            },
            "-c" => match args.get(i + 1) {
                Some(cmd) if !cmd.is_empty() && cmd != "-c" && cmd != "-s" => {
                    commands.push(cmd.clone());
                    i += 2;
                }
                _ => return CliOutcome::Error("missing command after -c".into()),
            },
            _ => i += 1,
        }
    }
    if commands.is_empty() {
        return CliOutcome::Gui;
    }
    let batch = Batch { settings, commands };
    if batch.headless() {
        CliOutcome::RunBatch(batch)
    } else {
        CliOutcome::Error(
            "CLI commands (-c) require `-c exit` for headless execution; non-exit `-c` commands are not supported".into(),
        )
    }
}

/// The batch request in `args` (without the program name), or `None` for a normal GUI launch.
pub(crate) fn parse(args: &[String]) -> Option<Batch> {
    match classify_args(args) {
        CliOutcome::RunBatch(batch) => Some(batch),
        _ => None,
    }
}

/// Run `batch` headlessly; returns the process exit code (`0` ok, `1` on the first failed command).
pub(crate) fn run(batch: &Batch) -> i32 {
    match run_inner(batch) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("miref: {message}");
            crate::log_sink::write(&format!("batch: {message}"));
            1
        }
    }
}

/// Resolve the temporary-library parent directory and optional `settings.json` bytes for a batch
/// run without mutating global `SETTINGS_FILE` (so batch runs never overwrite the live settings).
/// Explicit `-s <path>` takes precedence over a portable `MiRef.ini` next to the binary.
fn resolve_batch_env(
    explicit: Option<&Path>,
    portable: Option<&Path>,
    config_root: &Path,
) -> Result<(PathBuf, Option<Vec<u8>>), String> {
    let settings_path = match explicit {
        Some(path) => {
            crate::portable_ini::ensure_settings_file(path)
                .map_err(|e| format!("could not create settings file {}: {e}", path.display()))?;
            Some(path)
        }
        None => portable,
    };
    if let Some(path) = settings_path {
        let bytes = crate::store::read_settings_at(path)
            .ok_or_else(|| format!("could not read settings file {}", path.display()))?;
        let temp_setting = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|val| val.get("tempFolder")?.as_str().map(str::to_owned));
        let temp_base = crate::store::temp_dir_for(temp_setting.as_deref());
        Ok((temp_base, Some(bytes)))
    } else {
        Ok((crate::store::temp_dir(config_root), None))
    }
}

fn run_inner(batch: &Batch) -> Result<(), String> {
    let portable = crate::portable_ini::portable_file();
    let config_root = crate::store::FileStore::config_root();
    run_inner_with_env(batch, portable.as_deref(), &config_root).map(|_| ())
}

fn run_inner_with_env(
    batch: &Batch,
    portable: Option<&Path>,
    config_root: &Path,
) -> Result<PathBuf, String> {
    let (temp_base, settings_bytes) = resolve_batch_env(batch.settings.as_deref(), portable, config_root)?;
    let scratch = tempfile::Builder::new()
        .prefix("miref-batch-")
        .tempdir_in(&temp_base)
        .or_else(|_| tempfile::tempdir())
        .map_err(|e| format!("could not create a temporary library: {e}"))?;
    let root = scratch.path().to_path_buf();
    let scratch_parent = root.parent().unwrap_or(&temp_base).to_path_buf();
    if let Some(bytes) = settings_bytes {
        std::fs::write(root.join("settings.json"), bytes).map_err(|e| e.to_string())?;
    }
    let mut core = Core::new(Box::new(crate::store::FileStore::with_root(root.clone())), 0x5eed);
    core.set_device(Box::new(crate::device::DesktopDevice::new(&root)));
    // One headless scene: imports open in this core instead of asking a window for a tab.
    let mut caps = ref_core::Capabilities::default();
    caps.tabs = false;
    core.set_capabilities(caps);
    for command in &batch.commands {
        let name = command_name(command);
        if name == "exit" {
            break;
        }
        let args: Vec<&str> = command.split(';').skip(1).map(str::trim).collect();
        step(&mut core, &name, &args).map_err(|e| format!("command \"{command}\" failed: {e}"))?;
    }
    Ok(scratch_parent)
}

/// The first `Effect::Error` of a batch of effects, as an error.
fn checked(effects: Vec<Effect>) -> Result<Vec<Effect>, String> {
    match effects.iter().find_map(|e| if let Effect::Error(m) = e { Some(m.clone()) } else { None }) {
        Some(message) => Err(message),
        None => Ok(effects),
    }
}

fn arg<'a>(args: &[&'a str], i: usize, what: &str) -> Result<&'a str, String> {
    args.get(i).copied().filter(|a| !a.is_empty()).ok_or_else(|| format!("missing {what}"))
}

fn need_board(core: &Core) -> Result<(), String> {
    if core.board().is_some() { Ok(()) } else { Err("no scene is loaded".into()) }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    ref_pur::write_atomic(path, bytes).map_err(|e| format!("{e:#}"))
}

fn run_action(core: &mut Core, action: Action) -> Result<Vec<Effect>, String> {
    let state = core.ui_state(false, false);
    checked(core.dispatch(Event::Run(action), &state))
}

fn step(core: &mut Core, name: &str, args: &[&str]) -> Result<(), String> {
    match name {
        "clearscene" => {
            checked(ref_core::library::create(core, "Scene", ""))?;
        }
        "load" => {
            let path = PathBuf::from(arg(args, 0, "file")?);
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("Scene.pur").to_owned();
            let state = core.ui_state(false, false);
            checked(core.dispatch(Event::File { purpose: "import".into(), name, bytes }, &state))?;
            need_board(core)?;
        }
        "save" => {
            need_board(core)?;
            let path = PathBuf::from(arg(args, 0, "file")?);
            let effects = checked(ref_core::library::export_pur(core))?;
            let bytes = effects
                .into_iter()
                .find_map(|e| if let Effect::SaveFile { bytes, .. } = e { Some(bytes) } else { None })
                .ok_or("the scene could not be written as .pur")?;
            write_file(&path, &bytes)?;
        }
        "exportscene" => {
            need_board(core)?;
            let path = PathBuf::from(arg(args, 0, "file")?);
            let size = |i: usize, default: u32| -> Result<u32, String> {
                match args.get(i).filter(|a| !a.is_empty()) {
                    Some(raw) => raw.parse::<u32>().ok().filter(|n| (1..=32_768).contains(n)).ok_or(format!("invalid size {raw}")),
                    None => Ok(default),
                }
            };
            let (width, height) = (size(1, 1920)?, size(2, 1080)?);
            let png = ref_core::export::render_board_png_cpu(core, width, height).map_err(|e| format!("{e:#}"))?;
            write_file(&path, &png)?;
        }
        "exportimages" => {
            need_board(core)?;
            let folder = PathBuf::from(arg(args, 0, "folder")?);
            let opts = ref_core::export::ImagesOptions::default();
            let effects = checked(ref_core::export::export_images_to(core, folder.to_string_lossy().into_owned(), &opts))?;
            std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            for effect in effects {
                if let Effect::SaveFiles { files, .. } = effect {
                    for (name, bytes) in files {
                        // Names come sanitized from the template; keep only the last component anyway.
                        let name = Path::new(&name).file_name().ok_or("invalid file name")?.to_owned();
                        write_file(&folder.join(name), &bytes)?;
                    }
                }
            }
        }
        "pack" => {
            need_board(core)?;
            if core.selection().is_empty() {
                run_action(core, Action::SelectAll)?;
            }
            run_action(core, Action::Arrange(ref_core::arrange::Layout::Pack))?;
        }
        other => return Err(format!("unknown command {other}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_settings_and_commands_and_strips_them_from_open_targets() {
        let raw = args(&["-s", "p.ini", "-c", "load;a.pur", "x.pur", "-c", "EXIT"]);
        let batch = parse(&raw).unwrap();
        assert_eq!(batch, Batch { settings: Some("p.ini".into()), commands: vec!["load;a.pur".into(), "EXIT".into()] });
        assert!(batch.headless());
        assert_eq!(strip_args(&raw), ["x.pur"]);
        assert!(parse(&args(&["-s", "p.ini", "a.pur"])).is_none(), "-s alone is a GUI launch");
        assert_eq!(settings_arg(&args(&["-s", "p.ini"])), Some("p.ini".into()));
        assert_eq!(classify_args(&args(&["-s", "p.ini", "a.pur"])), CliOutcome::Gui);
    }

    #[test]
    fn non_exit_batch_and_dangling_flags_return_error() {
        assert!(
            matches!(classify_args(&args(&["-c", "explode"])), CliOutcome::Error(msg) if msg.contains("exit")),
            "-c without exit must error instead of opening a blank GUI"
        );
        assert!(
            matches!(classify_args(&args(&["-c", "load;a.pur", "-c", "exportScene;out.png"])), CliOutcome::Error(_)),
            "multi-command -c without exit must error"
        );
        assert!(
            matches!(classify_args(&args(&["-c"])), CliOutcome::Error(msg) if msg.contains("-c")),
            "dangling -c must error"
        );
        assert!(
            matches!(classify_args(&args(&["-s"])), CliOutcome::Error(msg) if msg.contains("-s")),
            "dangling -s must error"
        );
        assert!(
            matches!(classify_args(&args(&["-c", "-s", "p.ini"])), CliOutcome::Error(msg) if msg.contains("-c")),
            "-c followed immediately by -s must error"
        );
    }

    #[test]
    fn batch_loads_packs_saves_and_exports_a_fixture_pur() {
        // Embedded, so the test binary also runs on a machine without the source tree (Windows VM).
        let out = tempfile::tempdir().unwrap();
        let fixture = out.path().join("note-styles.pur");
        std::fs::write(&fixture, include_bytes!("../../../fixtures/note-styles.pur")).unwrap();
        let (pur, png) = (out.path().join("saved.pur"), out.path().join("scene.png"));
        let ini = out.path().join("p.ini");
        std::fs::write(&ini, "[General]\ngenerateSceneThumbnails=false\n").unwrap();
        let batch = Batch {
            settings: Some(ini),
            commands: vec![
                format!("load;{}", fixture.display()),
                "pack".into(),
                format!("save;{}", pur.display()),
                format!("exportScene;{};320;200", png.display()),
                "exit".into(),
                "load;never-run.pur".into(),
            ],
        };
        assert_eq!(run(&batch), 0);
        assert!(ref_pur::read(&pur).is_ok_and(|b| !b.texts.is_empty()), "saved .pur reads back with its notes");
        let size = image::image_dimensions(&png).unwrap();
        assert_eq!(size, (320, 200));

        let failing = Batch { settings: None, commands: vec!["clearScene".into(), "load;/no/such.pur".into(), "exit".into()] };
        assert_eq!(run(&failing), 1);
        let unknown = Batch { settings: None, commands: vec!["explode".into()] };
        assert_eq!(run(&unknown), 1);
    }

    #[test]
    fn missing_settings_file_is_created_with_defaults() {
        let out = tempfile::tempdir().unwrap();
        for name in ["fresh.ini", "sub/fresh.json"] {
            let settings = out.path().join(name);
            assert!(!settings.exists());
            let batch = Batch {
                settings: Some(settings.clone()),
                commands: vec!["clearScene".into(), "exit".into()],
            };
            assert_eq!(run(&batch), 0, "-s {name} must create defaults instead of failing");
            assert!(settings.is_file(), "{name} should be created on disk");
        }
    }

    #[test]
    fn batch_honors_portable_ini_and_settings_temp_folder() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        std::fs::create_dir_all(&config_root).unwrap();
        let portable_tmp = root.path().join("portable-tmp");
        let explicit_tmp = root.path().join("explicit-tmp");

        let portable_ini = root.path().join("MiRef.ini");
        let portable_contents = format!(
            "[General]\ntempFolder={}\ngenerateSceneThumbnails=false\n",
            serde_json::to_string(&portable_tmp.to_string_lossy()).unwrap()
        );
        std::fs::write(&portable_ini, &portable_contents).unwrap();

        let explicit_ini = root.path().join("custom.ini");
        let explicit_contents = format!(
            "[General]\ntempFolder={}\nundoHistorySize=42\n",
            serde_json::to_string(&explicit_tmp.to_string_lossy()).unwrap()
        );
        std::fs::write(&explicit_ini, &explicit_contents).unwrap();

        // 1. Portable MiRef.ini (no -s): uses portable tempFolder and seeds settings without mutating MiRef.ini.
        let (dir, bytes) = resolve_batch_env(None, Some(&portable_ini), &config_root).unwrap();
        assert_eq!(dir, portable_tmp);
        let parsed: serde_json::Value = serde_json::from_slice(&bytes.unwrap()).unwrap();
        assert_eq!(parsed["generateSceneThumbnails"], false);

        let batch_portable = Batch { settings: None, commands: vec!["clearScene".into(), "exit".into()] };
        let used_parent = run_inner_with_env(&batch_portable, Some(&portable_ini), &config_root).unwrap();
        assert_eq!(used_parent, portable_tmp, "batch scratch dir must live inside portable tempFolder");
        assert_eq!(
            std::fs::read_to_string(&portable_ini).unwrap(),
            portable_contents,
            "batch run must not mutate live portable MiRef.ini"
        );

        // 2. Explicit -s overrides portable MiRef.ini for both tempFolder and settings.
        let (dir, bytes) = resolve_batch_env(Some(&explicit_ini), Some(&portable_ini), &config_root).unwrap();
        assert_eq!(dir, explicit_tmp);
        let parsed: serde_json::Value = serde_json::from_slice(&bytes.unwrap()).unwrap();
        assert_eq!(parsed["undoHistorySize"], 42);

        let batch_explicit = Batch {
            settings: Some(explicit_ini.clone()),
            commands: vec!["clearScene".into(), "exit".into()],
        };
        let used_parent = run_inner_with_env(&batch_explicit, Some(&portable_ini), &config_root).unwrap();
        assert_eq!(used_parent, explicit_tmp, "batch scratch dir must live inside -s tempFolder");
        assert_eq!(std::fs::read_to_string(&explicit_ini).unwrap(), explicit_contents);
    }
}
