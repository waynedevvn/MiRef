//! Windows path and replace helpers. Drive for Desktop keeps backup files open
//! while it uploads them; POSIX rename/delete still succeeds on Windows 10+.
use std::alloc::{Layout, alloc, dealloc};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileDispositionInfoEx, FileRenameInfoEx, SetFileInformationByHandle,
};
use windows_sys::Win32::System::WindowsProgramming::{
    FILE_RENAME_FLAG_POSIX_SEMANTICS, FILE_RENAME_FLAG_REPLACE_IF_EXISTS,
};

pub(super) fn extended(path: &Path) -> PathBuf {
    if is_verbatim(path) {
        return path.to_path_buf();
    }
    let abs = if path.is_absolute() {
        lexical(path)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => lexical(&cwd.join(path)),
            Err(_) => lexical(path),
        }
    };
    let text = abs.to_string_lossy().replace('/', "\\");
    if text.starts_with(r"\\?\") {
        return PathBuf::from(text);
    }
    if let Some(rest) = text.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{}", rest.trim_start_matches('\\')))
    } else {
        PathBuf::from(format!(r"\\?\{text}"))
    }
}

fn is_verbatim(path: &Path) -> bool {
    path.as_os_str().encode_wide().take(4).eq([b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16])
}

fn lexical(path: &Path) -> PathBuf {
    let mut prefix = String::new();
    let mut rooted = false;
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => prefix = p.as_os_str().to_string_lossy().replace('/', "\\"),
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => { parts.pop(); }
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        }
    }
    let mut out = prefix;
    if (rooted || !out.is_empty()) && !out.ends_with('\\') {
        out.push('\\');
    }
    out.push_str(&parts.join("\\"));
    PathBuf::from(out)
}

fn open_delete(path: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(super) fn posix_replace(from: &Path, to: &Path) -> io::Result<()> {
    let file = open_delete(from)?;
    let dest = extended(to);
    let mut wide: Vec<u16> = dest.as_os_str().encode_wide().collect();
    wide.push(0);
    let name_bytes = (wide.len() - 1) * 2;
    let name_len = u32::try_from(name_bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path too long"))?;
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = offset + name_bytes + 2;
    let layout = Layout::from_size_align(size, std::mem::align_of::<FILE_RENAME_INFO>())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "rename layout"))?;
    unsafe {
        let info = alloc(layout).cast::<FILE_RENAME_INFO>();
        if info.is_null() {
            return Err(io::Error::from(io::ErrorKind::OutOfMemory));
        }
        (*info).Anonymous.Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = name_len;
        std::ptr::copy_nonoverlapping(wide.as_ptr(), (*info).FileName.as_mut_ptr(), wide.len());
        let ok = SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfoEx, info.cast(), size as u32);
        dealloc(info.cast(), layout);
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) fn posix_delete(path: &Path) -> io::Result<()> {
    let file = open_delete(path)?;
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_letter_and_forward_slashes_become_verbatim() {
        let path = extended(Path::new(r"G:\Shared drives\E18 Ref"));
        assert_eq!(path, PathBuf::from(r"\\?\G:\Shared drives\E18 Ref"));
        let path = extended(Path::new("G:/Shared drives/E18 Ref"));
        assert_eq!(path, PathBuf::from(r"\\?\G:\Shared drives\E18 Ref"));
    }

    #[test]
    fn unc_shared_drive_becomes_verbatim() {
        let path = extended(Path::new(r"\\server\share\E18 Ref"));
        assert_eq!(path, PathBuf::from(r"\\?\UNC\server\share\E18 Ref"));
    }
}
