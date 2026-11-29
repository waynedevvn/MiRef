//! Validate PE architecture and VERSIONINFO without executing downloaded code.
#[cfg(windows)]
pub fn verify_identity(path: &std::path::Path, expected: &str) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{
        io::{Read, Seek, SeekFrom},
        os::windows::ffi::OsStrExt,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    let mut file = std::fs::File::open(path)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    ensure!(&dos[..2] == b"MZ", "not a PE executable");
    file.seek(SeekFrom::Start(
        u32::from_le_bytes(dos[60..64].try_into()?) as u64
    ))?;
    let mut pe = [0; 6];
    file.read_exact(&mut pe)?;
    ensure!(
        &pe[..4] == b"PE\0\0" && u16::from_le_bytes([pe[4], pe[5]]) == 0x8664,
        "not a Windows x86_64 executable"
    );
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: all API pointers reference live, sized buffers; queried pointers
    // are owned by `data` and read only while that buffer is alive.
    unsafe {
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), std::ptr::null_mut());
        ensure!(
            size > 0 && size <= 1024 * 1024,
            "missing executable version info"
        );
        let mut data = vec![0u8; size as usize];
        ensure!(
            GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) != 0,
            "read version info failed"
        );
        for (name, value) in [
            ("ProductName", "MiRef"),
            ("OriginalFilename", "MiRef.exe"),
            ("FileVersion", expected),
        ] {
            let query: Vec<u16> = format!("\\StringFileInfo\\040904b0\\{name}\0")
                .encode_utf16()
                .collect();
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            ensure!(
                VerQueryValueW(data.as_ptr().cast(), query.as_ptr(), &mut ptr, &mut len) != 0
                    && !ptr.is_null()
                    && len > 0,
                "missing product identity"
            );
            let actual =
                String::from_utf16(std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize))
                    .context("invalid version string")?;
            ensure!(
                actual.trim_end_matches('\0') == value,
                "executable {name} mismatch"
            );
        }
    }
    Ok(())
}
