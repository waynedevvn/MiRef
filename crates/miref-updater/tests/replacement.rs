#[path = "../src/replacement.rs"]
mod replacement;
use replacement::*;
use std::fs;

#[test]
fn replacement_keeps_backup_and_rollback_preserves_siblings() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("MiRef.exe");
    let staged = d.path().join("new.exe");
    let backup = d.path().join("MiRef.exe.bak");
    let sibling = d.path().join("board.miref");
    fs::write(&target, b"old").unwrap();
    fs::write(&staged, b"new").unwrap();
    fs::write(&sibling, b"board").unwrap();
    replace_installation(&target, &staged, &backup).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert_eq!(fs::read(&backup).unwrap(), b"old");
    rollback_installation(&target, &backup).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert_eq!(fs::read(&sibling).unwrap(), b"board");
}

#[test]
fn replacement_failed_stage_leaves_old_target() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("MiRef.exe");
    fs::write(&target, b"old").unwrap();
    assert!(
        replace_installation(
            &target,
            &d.path().join("absent"),
            &d.path().join("MiRef.exe.bak")
        )
        .is_err()
    );
    assert_eq!(fs::read(&target).unwrap(), b"old");
    let staged = d.path().join("stage");
    fs::create_dir(&staged).unwrap();
    assert!(replace_installation(&target, &staged, &d.path().join("MiRef.exe.bak")).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"old");
}

#[test]
fn replacement_rejects_backup_alias_of_target() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("MiRef.exe");
    let staged = d.path().join("new.exe");
    fs::create_dir(d.path().join("nested")).unwrap();
    fs::write(&target, b"old").unwrap();
    fs::write(&staged, b"new").unwrap();
    assert!(replace_installation(&target, &staged, &d.path().join("nested/../MiRef.exe")).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"old");
}

#[cfg(unix)]
#[test]
fn replacement_failed_second_rename_restores_original() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let readonly = d.path().join("readonly");
    fs::create_dir(&readonly).unwrap();
    let target = d.path().join("MiRef.exe");
    let staged = readonly.join("new.exe");
    fs::write(&target, b"old").unwrap();
    fs::write(&staged, b"new").unwrap();
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o555)).unwrap();
    let result = replace_installation(&target, &staged, &d.path().join("MiRef.previous.exe"));
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert_eq!(fs::read(&staged).unwrap(), b"new");
}

#[cfg(unix)]
#[test]
fn replacement_rejects_symlinks() {
    let d = tempfile::tempdir().unwrap();
    let real = d.path().join("real");
    let target = d.path().join("MiRef.exe");
    let stage = d.path().join("new");
    fs::write(&real, b"old").unwrap();
    fs::write(&stage, b"new").unwrap();
    std::os::unix::fs::symlink(&real, &target).unwrap();
    assert!(replace_installation(&target, &stage, &d.path().join("MiRef.exe.bak")).is_err());
    assert_eq!(fs::read(&real).unwrap(), b"old");
}
