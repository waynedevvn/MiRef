# MiRef packaging

The shipping desktop app is `spikes/gpui-native`. The release scripts build local artifacts only; publishing update feeds is a separate operation.

## Inputs

Both scripts require:

- `MIREF_VERSION`: semver such as `0.2.0-beta.4`.
- `MIREF_BUILD`: positive integer greater than the live feed build.
- `MIREF_SECRETS`: directory containing release secrets, including the Google OAuth client and (for macOS) Apple notarization settings.

The release key is read from `~/.config/miref/release-key.pem`. macOS signing also reads the Developer ID keychain under `~/.config/miref/apple-signing`; the script selects the installed `Developer ID Application` identity. Keep these paths local and out of the repository.

## Outputs

```sh
MIREF_VERSION=0.2.0 MIREF_BUILD=12 MIREF_SECRETS=/path/to/secrets \
  bash scripts/release_desktop_mac.sh
MIREF_VERSION=0.2.0 MIREF_BUILD=12 MIREF_SECRETS=/path/to/secrets \
  bash scripts/release_desktop_windows.sh
```

The macOS script builds arm64 and x86_64 binaries, the `MiRefUpdater` helper, and the thumbnail extension, then produces `dist/<version>/MiRef-<version>-macos.dmg`. It signs and notarizes the app and disk image. Set `MIREF_LOCAL_TEST_APP=1` to stop after signing for local update testing.

The Windows script cross-builds x86_64 and produces `dist/<version>/MiRef-<version>-windows-x86_64.zip` containing `MiRef.exe`, `MiRefUpdater.exe`, and `miref_thumbs_win.dll`.

`sign_studio_release.cjs` retains its legacy name because the live update feeds use the Studio product and feed identifiers. It signs a generated archive manifest; it does not publish anything.

## Installers (Windows NSIS, Linux deb/rpm)

These package an already built app; they never build, sign or publish.

Windows: stage `MiRef.exe`, `MiRefUpdater.exe` and `miref_thumbs_win.dll` in one folder, then
`makensis -DVERSION=0.2.0 -DSTAGE=<folder> -DOUTFILE=MiRef-0.2.0-setup.exe packaging/windows/installer.nsi`.
Silent install for IT deployment:

```bat
MiRef-0.2.0-setup.exe /S                      rem per user, default folder
MiRef-0.2.0-setup.exe /S /ALLUSERS            rem per machine (elevated prompt)
MiRef-0.2.0-setup.exe /S /D=C:\Tools\MiRef    rem custom folder; /D= must be the last argument
"C:\Tools\MiRef\Uninstall.exe" /S             rem silent uninstall
```

The installer registers `.mir` and the Explorer thumbnail handler (`.mir` and `.pur` previews).
It never associates `.pur`.

Linux: `MIREF_VERSION=0.2.0 MIREF_BIN=<built miref-gpui> bash packaging/linux/package_linux.sh [deb] [rpm]`
writes `dist/<version>/miref_<version>_amd64.deb` and `miref-<version>-1.x86_64.rpm`. Silent install:
`sudo apt-get install -y ./miref_0.2.0_amd64.deb` or `sudo dnf install -y ./miref-0.2.0-1.x86_64.rpm`.
