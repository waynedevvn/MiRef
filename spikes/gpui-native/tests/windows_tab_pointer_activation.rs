//! Cross-host unit-test harness for the Windows tab-pointer polling, Z-ordered mixed-DPI hit
//! testing and SID/`config_root`-scoped warm activation handoff (Wave 3, `tabs-win-pointer-open`).
//!
//! `platform/mod.rs` gates `mod windows;` to `target_os = "windows"`, so on macOS/Linux these
//! modules are never part of the binary crate and their `#[cfg(test)]` suites would not run. This
//! integration test compiles the very same production files through `#[path]`, with every Win32 FFI
//! block gated by `cfg(target_os = "windows")`, so the pure logic and its tests run on the
//! development host exactly as they do on Windows.
//!
//! The warm activation logic moved to the shared `platform/activation.rs` (compiled and tested in
//! the binary on every host), so only the pointer file is imported here: compiling the whole `platform::windows` module
//! would also run the unrelated dialog, OLE, window-state and surface-registry suites in a target
//! that is only here for the activation and pointer logic.
#![cfg(not(target_os = "windows"))]

#[path = "../src/platform/windows/tab_pointer.rs"]
mod tab_pointer;
