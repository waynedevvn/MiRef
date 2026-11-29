//! Filesystem-only transitions, also exercised on non-Windows test hosts.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

pub fn regular_file(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink(),
        "not a regular executable"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "reparse points are not supported"
        );
    }
    Ok(())
}

pub fn replace_installation(target: &Path, staged: &Path, backup: &Path) -> Result<()> {
    regular_file(target)?;
    regular_file(staged)?;
    let target = target.canonicalize()?;
    let staged = staged.canonicalize()?;
    let parent = target.parent().context("target has no parent")?;
    ensure!(
        backup
            .parent()
            .context("backup has no parent")?
            .canonicalize()?
            == parent,
        "backup must be a sibling"
    );
    let backup = parent.join(backup.file_name().context("backup has no filename")?);
    ensure!(
        target != staged && backup != target && backup != staged,
        "overlapping installation paths"
    );
    // Rename replaces the prior backup atomically; do not delete it first. A
    // locked target must not cost the user their previous recovery executable.
    if backup.try_exists()? {
        regular_file(&backup)?;
    }
    fs::rename(&target, &backup)
        .context("installation is not writable; choose a user-writable folder (no elevation)")?;
    if let Err(error) = fs::rename(&staged, &target) {
        fs::rename(&backup, &target).context("replacement failed and backup restoration failed")?;
        return Err(error.into());
    }
    Ok(())
}

pub fn rollback_installation(target: &Path, backup: &Path) -> Result<()> {
    regular_file(backup)?;
    let parent = target
        .parent()
        .context("target has no parent")?
        .canonicalize()?;
    ensure!(
        backup
            .parent()
            .context("backup has no parent")?
            .canonicalize()?
            == parent,
        "backup must be a sibling"
    );
    if target.try_exists()? {
        regular_file(target)?;
        // Windows rename replaces an existing file atomically without deleting
        // the backup first; a failed restore leaves both files available.
    }
    let target = parent.join(target.file_name().context("target has no filename")?);
    let backup = backup.canonicalize()?;
    ensure!(target != backup, "overlapping rollback paths");
    fs::rename(&backup, &target).context("could not restore previous executable")?;
    Ok(())
}
