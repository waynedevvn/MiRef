# Development

## Quick start

macOS:

```sh
scripts/setup.sh --yes
scripts/build.sh --run
```

Windows PowerShell:

```powershell
.\scripts\setup.ps1 -Yes
.\scripts\build.ps1 -Run
```

Use `--web` or `-Web` with setup when working on the web build. On Linux, `scripts/build.sh` runs the core tests; the native desktop bundle targets macOS and Windows.

The macOS build writes an ad-hoc signed, unsigned-for-distribution bundle to `dist/local/MiRef.app`. It uses the public n0 relay default and no keeper or release secrets. `--debug` builds the debug binary without changing the bundle layout.

## Repository layout

| Path | What it is |
|---|---|
| `crates/ref-core` | The app logic shared by every front end: board model, tools, panels, actions, sync state |
| `crates/ref-scene`, `crates/ref-canvas`, `crates/ref-text` | Scene building, the GPU canvas and text (distance-field glyphs) |
| `crates/ref-editor`, `crates/ref-model`, `crates/ref-store` | Document editing, the CRDT board document and on-disk storage |
| `crates/ref-sync`, `crates/ref-keep`, `crates/miref-keeper` | Peer-to-peer sync, encrypted keep records and the keep-online server |
| `crates/ref-import`, `crates/ref-pur` | `.pur` reading, writing and conversion |
| `crates/miref-web` | The WebAssembly build of the core used by `web/` |
| `crates/miref-updater`, `crates/miref-thumbs-win` | Signed self-update and Windows Explorer thumbnails |
| `spikes/gpui-native` | The desktop app (native UI on [gpui](https://github.com/zed-industries/zed)) |
| `web/` | The browser viewer and editor (TypeScript, Svelte, Vite) |
| `website/` | The homepage |
| `docs/` | Design notes, specs and architecture decisions |

## Building

You need Rust 1.98 (`rustup toolchain install 1.98`). The web build also needs Node.js, pnpm, `wasm-pack`, `wasm-opt` (Binaryen), and the `wasm32-unknown-unknown` Rust target. The build script sources `scripts/web_env.sh`, which configures LLVM tools for a Homebrew installation; adjust that configuration for your environment if needed.

```sh
# Desktop app (macOS or Windows)
(cd spikes/gpui-native && cargo run --release)

# Core tests
cargo test --workspace

# Web build (output in dist/web)
bash scripts/build_web.sh

# Web end-to-end tests (Playwright)
bash scripts/test_web_e2e.sh
```

Release packaging (signed DMG, Windows zip, update feeds) lives in `scripts/release_desktop_*.sh`; see
[packaging/README.md](../packaging/README.md). Those scripts expect your own signing identity and keys.

### Optional Google sign-in

Google sign-in is off unless you build with your own Desktop OAuth client: put the client JSON at
`secrets/google_oauth_client.json` (ignored by git) or point `MIREF_OAUTH_JSON` at it.

### Test boards

A few tests open large real-world `.pur` boards that cannot be published. They look for them in `fixtures/` and are
skipped when the file is missing; `fixtures/note-styles.pur` is included.

## WebRTC direct path (opt-in)

Direct WebRTC data channels between web and web/desktop peers are **off by default**. Configuration is read once when a sync node starts; restart the desktop app or reload the browser tab to apply changes. Invalid values fail closed (stay off).

- Native: `MIREF_WEBRTC=1` enables it (`0` or unset disables it); `MIREF_WEBRTC_STUN` sets the STUN server list.
- Web: `localStorage.setItem("miref.webrtc", "1")` enables it (`"0"` or unset disables it); `localStorage.setItem("miref.webrtc.stun", ...)` sets the STUN server list. Unavailable `localStorage` leaves it off without blocking boot.

`MIREF_WEBRTC_STUN` / `miref.webrtc.stun` accepts up to four comma-separated `stun:host[:port]` URLs (no credentials, query strings, paths, `stuns:`, or `turn:`). Leave unset for the default (`stun:stun.cloudflare.com:3478`); set to an empty string for host candidates only (useful in local tests).

## Installers

`packaging/windows/installer.nsi` (NSIS) and `packaging/linux/package_linux.sh` (`.deb`/`.rpm`) wrap an already built app; they are not release scripts. Silent installs: Windows `MiRef-setup.exe /S [/ALLUSERS] [/D=<dir>]`, Debian `sudo apt-get install -y ./miref_<ver>_amd64.deb`, Fedora `sudo dnf install -y ./miref-<ver>-1.x86_64.rpm`. See `packaging/README.md`.
