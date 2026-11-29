<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/miref-wordmark.svg">
    <img alt="MiRef" src="website/assets/miref-wordmark-light.svg" width="260">
  </picture>

  <p>A shared canvas for your visual references.</p>

  [![License: PolyForm Noncommercial or Internal Use](https://img.shields.io/badge/license-PolyForm%20Noncommercial%20%7C%20Internal%20Use-blue.svg)](LICENSE)
  [![Latest release](https://img.shields.io/github/v/release/waynedevvn/MiRef?include_prereleases&label=release)](https://github.com/waynedevvn/MiRef/releases/latest)
  ![Platforms: macOS, Windows, Web](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Web-555)
  [![Discussions](https://img.shields.io/badge/GitHub-Discussions-8957e5?logo=github)](https://github.com/waynedevvn/MiRef/discussions)

  [Website](https://miref.e18.us) · [Download](https://github.com/waynedevvn/MiRef/releases/latest) · [Discussions](https://github.com/waynedevvn/MiRef/discussions) · [Wiki](https://github.com/waynedevvn/MiRef/wiki)
</div>

<!-- TODO: replace with a real app screenshot/GIF -->
![A MiRef board for a game concept, in the dark theme](website/assets/gallery-hyper-casual.svg)

## Why MiRef

MiRef gives your images and ideas a place to live together. Arrange references on an open canvas, add notes and marks, and invite others to work alongside you. Your board stays useful as a local file, too.

## Features

**Collect**

- Bring images, GIFs, videos, screenshots and browser links onto one canvas.
- Arrange references with frames, notes, swatches and connectors; crop, flip and adjust images.

**Mark up**

- Draw with pen and highlighter, add shapes and arrows, and leave comments.

**Share**

- Share a link for live collaboration on desktop or in a browser.
- Optionally [keep a board online](docs/keeper.md) with an end-to-end encrypted copy.

**Files**

- Save portable `.mir` boards and import or export PureRef `.pur` files.
- Work in English, Vietnamese, German, Spanish, French, Japanese, Korean, Brazilian Portuguese or Simplified Chinese.

## Download

Get the macOS or Windows app from [GitHub Releases](https://github.com/waynedevvn/MiRef/releases/latest) or [the website](https://miref.e18.us). MiRef is in beta; the desktop app can update itself. Shared boards can also be opened in a web browser.

## Quick start

1. Open MiRef and create a new board.
2. Drop images onto the canvas and arrange them.
3. Hold Space and drag to pan; use the wheel or pinch to zoom.
4. Choose a drawing tool or add a note to mark up your references.
5. Save the board as a `.mir` file.
6. Use Share to copy a link and invite someone to the board.

## Community

Ask questions and share ideas in [Discussions](https://github.com/waynedevvn/MiRef/discussions). Report bugs in [Issues](https://github.com/waynedevvn/MiRef/issues). See [Contributing](CONTRIBUTING.md) to help improve MiRef.

## Build from source

macOS:

```sh
scripts/setup.sh --yes
scripts/build.sh --run
```

Windows (PowerShell):

```powershell
.\scripts\setup.ps1 -Yes
.\scripts\build.ps1 -Run
```

The setup script checks Rust 1.98 and the platform build tools and asks before installing anything. The build writes a
local app to `dist/local/` that uses the public relay and no keeper. Add `--web` (or `-Web`) to setup for the web build.
See the [development guide](docs/development.md) for tests and the repository layout.

## License

MiRef is source-available under your choice of two licenses: the [PolyForm Noncommercial License 1.0.0](LICENSE)
with the [MiRef attribution condition](LICENSE-ATTRIBUTION.md), or the
[PolyForm Internal Use License 1.0.0](LICENSE-INTERNAL-USE). They are not OSI open source licenses.

**Free:** personal use with no anticipated commercial application (including study, hobby projects and personal
research); any use by charities, schools and universities, public research organizations, public safety and health
services, and government institutions, regardless of funding; and use, changes and forks for the internal business
operations of any company, as long as the software stays inside that company.

**Paid:** selling MiRef or anything built from it, distributing it to anyone outside your company for a commercial
purpose, or offering it to others as a service needs a commercial license. Request one at
<https://miref.e18.us/licence>.

**If you publish anything built from MiRef**, in an app store or marketplace, on a website or web app, or as a download,
show `Based on MiRef by Wayne - https://github.com/waynedevvn/MiRef` where users can see it: in the product's About or
credits screen (or the site footer) and in the store or download page description. This is a license condition. Also:

- keep [`LICENSE`](LICENSE), [`LICENSE-INTERNAL-USE`](LICENSE-INTERNAL-USE), [`LICENSE-ATTRIBUTION.md`](LICENSE-ATTRIBUTION.md) and [`NOTICE`](NOTICE) with every copy;
- use your own name and logo. See the [trademark policy](TRADEMARKS.md);
- mark the files you changed (project guidance).

Bundled third-party code and fonts keep their own licenses; see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## Acknowledgements

MiRef uses [GPUI](https://github.com/zed-industries/zed) from Zed, [wgpu](https://wgpu.rs/) for rendering and [iroh](https://www.iroh.computer/) for peer-to-peer networking. Thank you to their contributors and the maintainers of MiRef's other dependencies.
