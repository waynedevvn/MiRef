# Third-party notices

MiRef's own code is licensed under the PolyForm Noncommercial License 1.0.0
(see `LICENSE` and `NOTICE`). This file lists the third-party components that
ship with MiRef and the terms that apply to them. Each section points at the
licence text kept in the repository.

## Vendored GPUI crates (Apache-2.0)

The GPUI desktop shell builds against three forked crates vendored under
`spikes/gpui-native/vendor/`. They keep their upstream Apache-2.0 licences and
copyright notices:

| Crate | Licence text |
| --- | --- |
| `gpui-fast-macos` | `spikes/gpui-native/vendor/gpui-fast-macos/LICENSE` |
| `gpui-fast-windows` | `spikes/gpui-native/vendor/gpui-fast-windows/LICENSE` |
| `gpui-pre-windows` | `spikes/gpui-native/vendor/gpui-pre-windows/LICENSE-APACHE` |

`gpui-fast` is Longbridge's fork of Zed's GPUI; the vendored copies keep the
upstream `Copyright 2022 - 2025 Zed Industries, Inc.` and `Copyright 2026
Longbridge` notices.

The vendored crates are modified copies, and the patches are in the vendored
source itself:

- `gpui-fast-macos` — input-method fix in `src/typed_text.rs`,
  `src/gpui_macos.rs` and `src/window.rs`: key characters that an input method
  commits as text (for example Vietnamese Telex/VNI tools) are handled as text
  instead of being treated as shortcuts or navigation keys.
- `gpui-fast-windows` and `gpui-pre-windows` — `build.rs` can stage prebuilt
  shader bytes shipped in `prebuilt/`, so Windows release builds can be
  cross-compiled from macOS without `fxc.exe`.

The three crates are wired in through the `[patch.crates-io]` table in
`spikes/gpui-native/Cargo.toml`.

## Fonts

Bundled font files and their licence texts:

| Font | Files | Licence | Licence text |
| --- | --- | --- | --- |
| Open Sans Regular, Bold | `crates/ref-text/fonts/OpenSans-Regular.ttf`, `OpenSans-Bold.ttf` | Apache-2.0 | `crates/ref-text/fonts/OpenSans-LICENSE.txt` |
| Open Sans Light | `crates/ref-text/fonts/OpenSans-Light.ttf` | OFL-1.1 | `crates/ref-text/fonts/OpenSans-Light-LICENSE.txt` |
| Noto Sans | `crates/ref-text/fonts/NotoSans.ttf` | OFL-1.1 | `crates/ref-text/fonts/NotoSans-OFL.txt` |
| Noto Color Emoji | `spikes/gpui-native/assets/fonts/NotoColorEmoji.ttf` | OFL-1.1 | `spikes/gpui-native/assets/fonts/NotoColorEmoji-LICENSE.txt` |
| IBM Plex Mono | `spikes/gpui-native/assets/fonts/IBMPlexMono-Regular.ttf`, `IBMPlexMono-Medium.ttf` | OFL-1.1 | `spikes/gpui-native/assets/fonts/OFL-IBMPlexMono.txt` |
| Plus Jakarta Sans | `spikes/gpui-native/assets/fonts/PlusJakartaSans-Regular.ttf`, `PlusJakartaSans-Medium.ttf`, `PlusJakartaSans-SemiBold.ttf`, `PlusJakartaSans-Bold.ttf` | OFL-1.1 | `spikes/gpui-native/assets/fonts/OFL-PlusJakartaSans.txt` |

## Lucian UX/UI Prompt elements (MIT)

The website adapts one element from the Lucian UX/UI Prompt
library (https://lucianlabs.dev/uxui-prompt):

- **#039** — `website/app.js` and `website/styles.css` (sliding pill tabs).

The source files keep the upstream credit comment. The elements are used under
the MIT licence, reproduced in full:

```text
MIT License

Copyright (c) 2026 Seokwoooo

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## perfect-freehand and freedraw

The Pen stabiliser and simulated-pressure recurrence follow
[perfect-freehand](https://github.com/steveruizok/perfect-freehand).
Its Rust port [freedraw](https://github.com/ducflair/freedraw) supplies the
stroke point implementation and the vendored outline routine. MiRef modifies
that routine to round the caps and sharp corners and preserve tapered starts.
Both are MIT-licensed.

```text
MIT License

Copyright (c) 2021 Stephen Ruiz Ltd
Copyright (c) 2025 Ducflair

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Rust dependencies

The table lists the registry crates the desktop app links, with the licence
declared by each crate. It is generated from offline cargo metadata for the
host platform:

- `spikes/gpui-native`, following normal dependencies of the `miref-gpui`
  binary.

Dev-dependencies and build-dependencies are skipped, and path packages (MiRef
itself and the vendored GPUI crates above) are excluded. Because Cargo resolves
different crates per target, regenerate the table on each release platform
(or pass `--platform <target-triple>`) to include that platform's crates:

```sh
python3 scripts/third_party_notices.py --write
python3 scripts/third_party_notices.py --check   # CI / pre-release check
```

MPL-2.0 crates are used unmodified. Their complete source for the exact
versions below is available on crates.io:

- `imbl` 7.0.2, `imbl-sized-chunks` 0.2.0 (`MPL-2.0+`) and `option-ext` 0.2.0
  (`MPL-2.0`) are compiled into the desktop binary and appear in the table.
- `avif-parse` 2.1.0 (`MPL-2.0`) reads AVIF containers for the pure-Rust AVIF
  decoder (with `rav1d`, `BSD-2-Clause`, built without assembly) used by
  Windows/Linux previews and desktop export. It is compiled into the desktop
  binary and appears in the table.
- `dwrote` 0.11.5 (`MPL-2.0`) is the DirectWrite font backend that
  `zed-font-kit` selects in Windows builds. It is not part of the macOS table
  because Cargo only resolves it for Windows targets.
- `dtoa-short` 0.3.5 (`MPL-2.0`) is reached through `cssparser` in the separate
- `cbindgen` 0.28.0 (`MPL-2.0`) is a build-time tool and is not distributed.

`r-efi` 5.3.0 and 6.0.0 offer `MIT OR Apache-2.0 OR LGPL-2.1-or-later`. MiRef
uses the MIT/Apache-2.0 option, not the LGPL branch; the crate is not linked in
the macOS or Windows desktop builds (it is a UEFI-target dependency).

The `hidapi` crate (SpaceMouse input) compiles the bundled HIDAPI C library
into the macOS build; on Windows it uses the crate's pure-Rust backend. HIDAPI
is offered under GPL-3.0, a BSD licence, or the original HIDAPI licence; MiRef
uses the BSD branch:

```text
Copyright (c) 2010, Alan Ott, Signal 11 Software
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

    * Redistributions of source code must retain the above copyright notice,
      this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright
      notice, this list of conditions and the following disclaimer in the
      documentation and/or other materials provided with the distribution.
    * Neither the name of Signal 11 Software nor the names of its
      contributors may be used to endorse or promote products derived from
      this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

If a crate in the table declares a choice of licences (for example `MIT OR
Apache-2.0`), MiRef uses the permissive branch listed first by the crate.

<!-- BEGIN GENERATED RUST TABLE -->
<!-- Generated by scripts/third_party_notices.py for aarch64-apple-darwin; 796 registry crates. Do not edit by hand. -->
| Crate | Version | Licence |
| --- | --- | --- |
| accesskit | 0.24.1 | MIT OR Apache-2.0 |
| accesskit_consumer | 0.38.0 | MIT OR Apache-2.0 |
| accesskit_macos | 0.26.3 | MIT OR Apache-2.0 |
| addr2line | 0.27.1 | Apache-2.0 OR MIT |
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| aead | 0.5.2 | MIT OR Apache-2.0 |
| aes | 0.8.4 | MIT OR Apache-2.0 |
| aes-gcm | 0.10.3 | Apache-2.0 OR MIT |
| ahash | 0.8.12 | MIT OR Apache-2.0 |
| aho-corasick | 1.1.5 | Unlicense OR MIT |
| aligned | 0.4.3 | MIT OR Apache-2.0 |
| aligned-vec | 0.6.4 | MIT |
| allocator-api2 | 0.2.21 | MIT OR Apache-2.0 |
| annotate-snippets | 0.12.18 | MIT OR Apache-2.0 |
| anstyle | 1.0.14 | MIT OR Apache-2.0 |
| anyhow | 1.0.104 | MIT OR Apache-2.0 |
| append-only-bytes | 0.1.12 | MIT |
| approx | 0.5.1 | Apache-2.0 |
| arbitrary | 1.5.0 | MIT OR Apache-2.0 |
| arc-swap | 1.9.5 | MIT OR Apache-2.0 |
| archery | 1.2.3 | MIT |
| arg_enum_proc_macro | 0.3.4 | MIT |
| arraydeque | 0.5.1 | MIT/Apache-2.0 |
| arrayref | 0.3.9 | BSD-2-Clause |
| arrayvec | 0.7.8 | MIT OR Apache-2.0 |
| arref | 0.1.0 | MIT |
| as-slice | 0.2.1 | MIT OR Apache-2.0 |
| ash | 0.38.0+1.3.281 | MIT OR Apache-2.0 |
| asn1-rs | 0.6.2 | MIT OR Apache-2.0 |
| asn1-rs | 0.7.2 | MIT OR Apache-2.0 |
| asn1-rs-derive | 0.5.1 | MIT OR Apache-2.0 |
| asn1-rs-derive | 0.6.0 | MIT OR Apache-2.0 |
| asn1-rs-impl | 0.2.0 | MIT/Apache-2.0 |
| assert_matches | 1.5.0 | MIT/Apache-2.0 |
| async-broadcast | 0.7.2 | MIT OR Apache-2.0 |
| async-channel | 2.5.0 | Apache-2.0 OR MIT |
| async-executor | 1.14.1 | Apache-2.0 OR MIT |
| async-fs | 2.2.0 | Apache-2.0 OR MIT |
| async-io | 2.6.0 | Apache-2.0 OR MIT |
| async-lock | 3.5.0 | Apache-2.0 OR MIT |
| async-net | 2.0.0 | Apache-2.0 OR MIT |
| async-process | 2.5.0 | Apache-2.0 OR MIT |
| async-signal | 0.2.14 | Apache-2.0 OR MIT |
| async-task | 4.7.1 | Apache-2.0 OR MIT |
| async-trait | 0.1.92 | MIT OR Apache-2.0 |
| atomic-waker | 1.1.2 | Apache-2.0 OR MIT |
| atomig | 0.4.3 | MIT/Apache-2.0 |
| atomig-macro | 0.4.0 | MIT/Apache-2.0 |
| av-scenechange | 0.14.1 | MIT |
| av1-grain | 0.2.5 | BSD-2-Clause |
| avif-parse | 2.1.0 | MPL-2.0 |
| avif-serialize | 0.8.9 | BSD-3-Clause |
| backon | 1.6.0 | Apache-2.0 |
| backtrace | 0.3.77 | MIT OR Apache-2.0 |
| base16ct | 1.0.0 | Apache-2.0 OR MIT |
| base62 | 2.2.6 | MIT |
| base64 | 0.22.1 | MIT OR Apache-2.0 |
| base64 | 0.23.1 | MIT OR Apache-2.0 |
| base64ct | 1.8.3 | Apache-2.0 OR MIT |
| bit-set | 0.10.0 | Apache-2.0 OR MIT |
| bit-vec | 0.9.1 | Apache-2.0 OR MIT |
| bit_field | 0.10.4 | MIT OR Apache-2.0 |
| bitflags | 1.3.2 | MIT/Apache-2.0 |
| bitflags | 2.13.2 | MIT OR Apache-2.0 |
| bitreader | 0.3.11 | MIT OR Apache-2.0 |
| bitstream-io | 4.10.0 | MIT/Apache-2.0 |
| blake3 | 1.8.7 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception |
| block | 0.1.6 | MIT |
| block-buffer | 0.10.4 | MIT OR Apache-2.0 |
| block-buffer | 0.12.1 | MIT OR Apache-2.0 |
| block-padding | 0.3.3 | MIT OR Apache-2.0 |
| block2 | 0.5.1 | MIT |
| block2 | 0.6.2 | MIT |
| blocking | 1.7.0 | Apache-2.0 OR MIT |
| bstr | 1.14.0 | MIT OR Apache-2.0 |
| bumpalo | 3.20.4 | MIT OR Apache-2.0 |
| bytecheck | 0.8.3 | MIT |
| bytecheck_derive | 0.8.3 | MIT |
| bytemuck | 1.25.2 | Zlib OR Apache-2.0 OR MIT |
| bytemuck_derive | 1.12.1 | Zlib OR Apache-2.0 OR MIT |
| byteorder | 1.5.0 | Unlicense OR MIT |
| byteorder-lite | 0.1.0 | Unlicense OR MIT |
| bytes | 1.12.2 | MIT |
| ccm | 0.5.0 | Apache-2.0 OR MIT |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 |
| chacha20 | 0.10.2 | MIT OR Apache-2.0 |
| chrono | 0.4.45 | MIT OR Apache-2.0 |
| cipher | 0.4.4 | MIT OR Apache-2.0 |
| cmov | 0.5.4 | Apache-2.0 OR MIT |
| cobs | 0.3.0 | MIT OR Apache-2.0 |
| codespan-reporting | 0.13.1 | Apache-2.0 |
| color_quant | 1.1.0 | MIT |
| concurrent-queue | 2.5.0 | Apache-2.0 OR MIT |
| const-oid | 0.10.3 | Apache-2.0 OR MIT |
| const-oid | 0.9.6 | Apache-2.0 OR MIT |
| const-random | 0.1.18 | MIT OR Apache-2.0 |
| const-random-macro | 0.1.16 | MIT OR Apache-2.0 |
| constant_time_eq | 0.4.2 | CC0-1.0 OR MIT-0 OR Apache-2.0 |
| convert_case | 0.10.0 | MIT |
| cordyceps | 0.3.5 | MIT |
| core-foundation | 0.10.1 | MIT OR Apache-2.0 |
| core-foundation | 0.9.4 | MIT OR Apache-2.0 |
| core-foundation-sys | 0.8.7 | MIT OR Apache-2.0 |
| core-graphics | 0.24.0 | MIT OR Apache-2.0 |
| core-graphics-types | 0.2.0 | MIT OR Apache-2.0 |
| core-text | 21.0.0 | MIT OR Apache-2.0 |
| core_maths | 0.1.1 | MIT |
| cpufeatures | 0.2.17 | MIT OR Apache-2.0 |
| cpufeatures | 0.3.1 | MIT OR Apache-2.0 |
| crc | 3.4.0 | MIT OR Apache-2.0 |
| crc-catalog | 2.5.0 | MIT OR Apache-2.0 |
| crc32c | 0.6.9 | MIT OR Apache-2.0 |
| crc32fast | 1.5.5 | MIT OR Apache-2.0 |
| crossbeam-channel | 0.5.17 | MIT OR Apache-2.0 |
| crossbeam-deque | 0.8.8 | MIT OR Apache-2.0 |
| crossbeam-epoch | 0.9.21 | MIT OR Apache-2.0 |
| crossbeam-utils | 0.8.23 | MIT OR Apache-2.0 |
| crunchy | 0.2.4 | MIT |
| crypto-common | 0.1.7 | MIT OR Apache-2.0 |
| crypto-common | 0.2.2 | MIT OR Apache-2.0 |
| ctor | 1.0.14 | Apache-2.0 OR MIT |
| ctr | 0.9.2 | MIT OR Apache-2.0 |
| ctutils | 0.4.8 | Apache-2.0 OR MIT |
| curve25519-dalek | 4.1.3 | BSD-3-Clause |
| curve25519-dalek | 5.0.0 | BSD-3-Clause |
| darling | 0.20.11 | MIT |
| darling_core | 0.20.11 | MIT |
| darling_macro | 0.20.11 | MIT |
| data-encoding | 2.11.1 | MIT |
| data-encoding-macro | 0.1.21 | MIT |
| data-encoding-macro-internal | 0.1.19 | MIT |
| data-url | 0.3.2 | MIT OR Apache-2.0 |
| der | 0.7.10 | Apache-2.0 OR MIT |
| der | 0.8.3 | Apache-2.0 OR MIT |
| der-parser | 10.0.0 | MIT OR Apache-2.0 |
| der-parser | 9.0.0 | MIT/Apache-2.0 |
| deranged | 0.5.9 | MIT OR Apache-2.0 |
| derive_arbitrary | 1.5.0 | MIT OR Apache-2.0 |
| derive_more | 2.1.1 | MIT |
| derive_more-impl | 2.1.1 | MIT |
| diatomic-waker | 0.2.3 | MIT OR Apache-2.0 |
| diff | 0.1.13 | MIT OR Apache-2.0 |
| digest | 0.10.7 | MIT OR Apache-2.0 |
| digest | 0.11.3 | MIT OR Apache-2.0 |
| dirs | 5.0.1 | MIT OR Apache-2.0 |
| dirs | 6.0.0 | MIT OR Apache-2.0 |
| dirs-sys | 0.4.1 | MIT OR Apache-2.0 |
| dirs-sys | 0.5.0 | MIT OR Apache-2.0 |
| dispatch2 | 0.3.1 | Zlib OR Apache-2.0 OR MIT |
| displaydoc | 0.2.7 | MIT OR Apache-2.0 |
| dlib | 0.5.3 | MIT |
| document-features | 0.2.12 | MIT OR Apache-2.0 |
| dyn-clone | 1.0.20 | MIT OR Apache-2.0 |
| ed25519 | 2.2.3 | Apache-2.0 OR MIT |
| ed25519 | 3.0.0 | Apache-2.0 OR MIT |
| ed25519-dalek | 2.2.0 | BSD-3-Clause |
| ed25519-dalek | 3.0.0 | BSD-3-Clause |
| either | 1.19.0 | MIT OR Apache-2.0 |
| embedded-io | 0.4.0 | MIT OR Apache-2.0 |
| embedded-io | 0.6.1 | MIT OR Apache-2.0 |
| encoding_rs | 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause |
| encoding_rs_io | 0.1.8 | MIT OR Apache-2.0 |
| ensure-cov | 0.1.0 | MIT OR Apache-2.0 |
| enum-as-inner | 0.5.1 | MIT/Apache-2.0 |
| enum-as-inner | 0.6.1 | MIT/Apache-2.0 |
| enum-assoc | 1.4.2 | MIT OR Apache-2.0 |
| enum-iterator | 2.3.0 | 0BSD |
| enum-iterator-derive | 1.5.0 | 0BSD |
| enum_dispatch | 0.3.13 | MIT OR Apache-2.0 |
| enumn | 0.1.14 | MIT OR Apache-2.0 |
| equator | 0.4.2 | MIT |
| equator-macro | 0.4.2 | MIT |
| equivalent | 1.0.3 | Apache-2.0 OR MIT |
| errno | 0.3.15 | MIT OR Apache-2.0 |
| etagere | 0.2.15 | MIT/Apache-2.0 |
| euclid | 0.22.14 | MIT OR Apache-2.0 |
| event-listener | 5.4.2 | Apache-2.0 OR MIT |
| event-listener-strategy | 0.5.4 | Apache-2.0 OR MIT |
| exr | 1.74.3 | BSD-3-Clause |
| fallible-iterator | 0.3.0 | MIT/Apache-2.0 |
| fallible-streaming-iterator | 0.1.9 | MIT/Apache-2.0 |
| fallible_collections | 0.5.2 | MIT OR Apache-2.0 |
| fastrand | 2.5.0 | Apache-2.0 OR MIT |
| fax | 0.2.7 | MIT |
| fdeflate | 0.3.7 | MIT OR Apache-2.0 |
| fdsm | 0.8.0 | MIT |
| fixedbitset | 0.5.9 | MIT OR Apache-2.0 |
| flate2 | 1.1.11 | MIT OR Apache-2.0 |
| float-cmp | 0.9.0 | MIT |
| float-ord | 0.3.2 | MIT / Apache-2.0 |
| float_next_after | 1.0.0 | MIT |
| fluent-uri | 0.1.4 | MIT |
| flume | 0.12.0 | Apache-2.0/MIT |
| fnv | 1.0.7 | Apache-2.0 / MIT |
| foldhash | 0.2.0 | Zlib |
| font-types | 0.12.7 | MIT OR Apache-2.0 |
| fontdb | 0.23.0 | MIT |
| foreign-types | 0.5.0 | MIT/Apache-2.0 |
| foreign-types-macros | 0.2.4 | MIT/Apache-2.0 |
| foreign-types-shared | 0.3.1 | MIT/Apache-2.0 |
| form_urlencoded | 1.2.2 | MIT OR Apache-2.0 |
| freedraw | 1.0.4 | MIT |
| futf | 0.1.5 | MIT / Apache-2.0 |
| futures | 0.3.34 | MIT OR Apache-2.0 |
| futures-buffered | 0.2.14 | MIT |
| futures-channel | 0.3.34 | MIT OR Apache-2.0 |
| futures-core | 0.3.34 | MIT OR Apache-2.0 |
| futures-executor | 0.3.34 | MIT OR Apache-2.0 |
| futures-io | 0.3.34 | MIT OR Apache-2.0 |
| futures-lite | 2.6.1 | Apache-2.0 OR MIT |
| futures-macro | 0.3.34 | MIT OR Apache-2.0 |
| futures-sink | 0.3.34 | MIT OR Apache-2.0 |
| futures-task | 0.3.34 | MIT OR Apache-2.0 |
| futures-util | 0.3.34 | MIT OR Apache-2.0 |
| generic-array | 0.14.7 | MIT |
| generic-btree | 0.10.8 | MIT |
| getrandom | 0.2.17 | MIT OR Apache-2.0 |
| getrandom | 0.3.4 | MIT OR Apache-2.0 |
| getrandom | 0.4.3 | MIT OR Apache-2.0 |
| ghash | 0.5.1 | Apache-2.0 OR MIT |
| gif | 0.14.2 | MIT OR Apache-2.0 |
| gimli | 0.34.0 | MIT OR Apache-2.0 |
| glam | 0.14.0 | MIT OR Apache-2.0 |
| glam | 0.15.2 | MIT OR Apache-2.0 |
| glam | 0.16.0 | MIT OR Apache-2.0 |
| glam | 0.17.3 | MIT OR Apache-2.0 |
| glam | 0.18.0 | MIT OR Apache-2.0 |
| glam | 0.19.0 | MIT OR Apache-2.0 |
| glam | 0.20.5 | MIT OR Apache-2.0 |
| glam | 0.21.3 | MIT OR Apache-2.0 |
| glam | 0.22.0 | MIT OR Apache-2.0 |
| glam | 0.23.0 | MIT OR Apache-2.0 |
| glam | 0.24.2 | MIT OR Apache-2.0 |
| glam | 0.25.0 | MIT OR Apache-2.0 |
| glam | 0.27.0 | MIT OR Apache-2.0 |
| glam | 0.28.0 | MIT OR Apache-2.0 |
| glam | 0.29.3 | MIT OR Apache-2.0 |
| glam | 0.30.10 | MIT OR Apache-2.0 |
| glam | 0.31.1 | MIT OR Apache-2.0 |
| glam | 0.32.1 | MIT OR Apache-2.0 |
| glob | 0.3.4 | MIT OR Apache-2.0 |
| global-hotkey | 0.10.0 | Apache-2.0 OR MIT |
| globset | 0.4.21 | Unlicense OR MIT |
| globwalk | 0.8.1 | MIT |
| glow | 0.17.0 | MIT OR Apache-2.0 OR Zlib |
| gpu-allocator | 0.28.0 | MIT OR Apache-2.0 |
| gpui-base | 0.8.1 | Apache-2.0 |
| gpui-component | 0.8.1 | Apache-2.0 |
| gpui-component-macros | 0.8.1 | Apache-2.0 |
| gpui-fast | 0.1.12 | Apache-2.0 |
| gpui-fast-apple | 0.1.12 | Apache-2.0 |
| gpui-fast-macros | 0.1.17 | Apache-2.0 |
| gpui-fast-platform | 0.1.12 | Apache-2.0 |
| gpui-kit | 0.8.1 | Apache-2.0 |
| gpui-kit-assets | 0.8.1 | Apache-2.0 |
| gpui-pre | 0.3.10 | Apache-2.0 |
| gpui-pre-apple | 0.3.10 | Apache-2.0 |
| gpui-pre-collections | 0.3.10 | Apache-2.0 |
| gpui-pre-derive-refineable | 0.3.10 | Apache-2.0 |
| gpui-pre-http-client | 0.3.10 | Apache-2.0 |
| gpui-pre-macos | 0.3.10 | Apache-2.0 |
| gpui-pre-macros | 0.3.10 | Apache-2.0 |
| gpui-pre-platform | 0.3.10 | Apache-2.0 |
| gpui-pre-refineable | 0.3.10 | Apache-2.0 |
| gpui-pre-scheduler | 0.3.10 | Apache-2.0 |
| gpui-pre-shared-string | 0.3.10 | Apache-2.0 |
| gpui-pre-sum-tree | 0.3.10 | Apache-2.0 |
| gpui-pre-util | 0.3.10 | Apache-2.0 |
| gpui-pre-ztracing | 0.3.10 | Apache-2.0 |
| gpui-pre-ztracing-macro | 0.3.10 | Apache-2.0 |
| granit-parser | 1.3.0 | MIT OR Apache-2.0 |
| h2 | 0.4.20 | MIT |
| half | 2.7.1 | MIT OR Apache-2.0 |
| harfrust | 0.16.0 | MIT |
| hash32 | 0.2.1 | MIT OR Apache-2.0 |
| hash32 | 0.3.1 | MIT OR Apache-2.0 |
| hashbrown | 0.14.5 | MIT OR Apache-2.0 |
| hashbrown | 0.16.1 | MIT OR Apache-2.0 |
| hashbrown | 0.17.1 | MIT OR Apache-2.0 |
| hashlink | 0.9.1 | MIT OR Apache-2.0 |
| heapless | 0.7.17 | MIT OR Apache-2.0 |
| heapless | 0.8.0 | MIT OR Apache-2.0 |
| heapless | 0.9.4 | MIT OR Apache-2.0 |
| heck | 0.4.1 | MIT OR Apache-2.0 |
| heck | 0.5.0 | MIT OR Apache-2.0 |
| hex | 0.4.3 | MIT OR Apache-2.0 |
| hidapi | 2.6.7 | MIT |
| hmac | 0.12.1 | MIT OR Apache-2.0 |
| html5ever | 0.27.0 | MIT OR Apache-2.0 |
| http | 1.5.0 | MIT OR Apache-2.0 |
| http-body | 1.1.0 | MIT |
| http-body-util | 0.1.5 | MIT |
| httparse | 1.10.1 | MIT OR Apache-2.0 |
| httpdate | 1.0.3 | MIT OR Apache-2.0 |
| hybrid-array | 0.4.15 | MIT OR Apache-2.0 |
| hyper | 1.12.0 | MIT |
| hyper-rustls | 0.27.10 | Apache-2.0 OR ISC OR MIT |
| hyper-util | 0.1.21 | MIT |
| iana-time-zone | 0.1.65 | MIT OR Apache-2.0 |
| icu_collections | 2.4.0 | Unicode-3.0 |
| icu_locale_core | 2.4.0 | Unicode-3.0 |
| icu_normalizer | 2.4.0 | Unicode-3.0 |
| icu_normalizer_data | 2.4.0 | Unicode-3.0 |
| icu_properties | 2.4.0 | Unicode-3.0 |
| icu_properties_data | 2.4.0 | Unicode-3.0 |
| icu_provider | 2.4.0 | Unicode-3.0 |
| ident_case | 1.0.1 | MIT/Apache-2.0 |
| identity-hash | 0.1.0 | Apache-2.0 OR MIT |
| idna | 1.1.0 | MIT OR Apache-2.0 |
| idna_adapter | 1.2.2 | Apache-2.0 OR MIT |
| igd-next | 0.18.0 | MIT |
| ignore | 0.4.34 | Unlicense OR MIT |
| image | 0.25.10 | MIT OR Apache-2.0 |
| image-webp | 0.2.4 | MIT OR Apache-2.0 |
| imagesize | 0.14.0 | MIT |
| imbl | 7.0.2 | MPL-2.0+ |
| imbl-sized-chunks | 0.2.0 | MPL-2.0+ |
| imgref | 1.12.3 | CC0-1.0 OR Apache-2.0 |
| indexmap | 2.14.2 | Apache-2.0 OR MIT |
| inout | 0.1.4 | MIT OR Apache-2.0 |
| instant | 0.1.13 | BSD-3-Clause |
| inventory | 0.3.25 | MIT OR Apache-2.0 |
| ipnet | 2.12.2 | MIT OR Apache-2.0 |
| iroh | 1.5.0 | MIT OR Apache-2.0 |
| iroh-base | 1.5.0 | MIT OR Apache-2.0 |
| iroh-dns | 1.5.0 | MIT OR Apache-2.0 |
| iroh-metrics | 1.0.3 | MIT OR Apache-2.0 |
| iroh-metrics-derive | 1.0.1 | MIT OR Apache-2.0 |
| iroh-relay | 1.5.0 | MIT OR Apache-2.0 |
| itertools | 0.11.0 | MIT OR Apache-2.0 |
| itertools | 0.12.1 | MIT OR Apache-2.0 |
| itertools | 0.13.0 | MIT OR Apache-2.0 |
| itertools | 0.14.0 | MIT OR Apache-2.0 |
| itoa | 1.0.19 | MIT OR Apache-2.0 |
| keyboard-types | 0.8.3 | MIT OR Apache-2.0 |
| keyring | 3.6.3 | MIT OR Apache-2.0 |
| khronos-egl | 6.0.0 | MIT/Apache-2.0 |
| kurbo | 0.13.1 | Apache-2.0 OR MIT |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 |
| leb128 | 0.2.7 | MIT OR Apache-2.0 |
| lebe | 0.5.3 | BSD-3-Clause |
| libc | 0.2.191 | MIT OR Apache-2.0 |
| libloading | 0.8.9 | ISC |
| libm | 0.2.16 | MIT |
| libmimalloc-sys | 0.1.49 | MIT |
| libsqlite3-sys | 0.30.1 | MIT |
| link-section | 0.19.4 | Apache-2.0 OR MIT |
| linktime-proc-macro | 0.2.3 | Apache-2.0 OR MIT |
| litemap | 0.8.3 | Unicode-3.0 |
| litrs | 1.0.1 | MIT OR Apache-2.0 |
| lock_api | 0.4.14 | MIT OR Apache-2.0 |
| log | 0.4.35 | MIT OR Apache-2.0 |
| loop9 | 0.1.5 | MIT |
| loro | 1.18.0 | MIT |
| loro-common | 1.18.0 | MIT |
| loro-delta | 1.18.0 | MIT |
| loro-internal | 1.18.0 | MIT |
| loro-kv-store | 1.18.0 | MIT |
| loro-rle | 1.6.0 | MIT |
| loro-thunderdome | 0.6.2 | MIT OR Apache-2.0 |
| loro_fractional_index | 1.18.0 | MIT |
| lru | 0.18.5 | MIT |
| lru | 0.19.0 | MIT |
| lru-slab | 0.1.3 | MIT OR Apache-2.0 OR Zlib |
| lsp-types | 0.97.0 | MIT |
| lyon | 1.0.19 | MIT OR Apache-2.0 |
| lyon_algorithms | 1.0.22 | MIT OR Apache-2.0 |
| lyon_geom | 1.0.20 | MIT OR Apache-2.0 |
| lyon_path | 1.0.19 | MIT OR Apache-2.0 |
| lyon_tessellation | 1.0.23 | MIT OR Apache-2.0 |
| lz4_flex | 0.11.7 | MIT |
| mac | 0.1.1 | MIT/Apache-2.0 |
| mac-addr | 0.3.0 | MIT |
| mach2 | 0.6.0 | BSD-2-Clause OR MIT OR Apache-2.0 |
| malloc_buf | 0.0.6 | MIT |
| markdown | 1.0.0 | MIT |
| markup5ever | 0.12.1 | MIT OR Apache-2.0 |
| markup5ever_rcdom | 0.3.0 | MIT OR Apache-2.0 |
| matrixmultiply | 0.3.11 | MIT/Apache-2.0 |
| maybe-rayon | 0.1.1 | MIT |
| md-5 | 0.10.6 | MIT OR Apache-2.0 |
| md5 | 0.7.0 | Apache-2.0/MIT |
| memchr | 2.8.3 | Unlicense OR MIT |
| memmap2 | 0.9.12 | MIT OR Apache-2.0 |
| memoffset | 0.9.1 | MIT |
| metal | 0.33.0 | MIT OR Apache-2.0 |
| mimalloc | 0.1.52 | MIT |
| mime | 0.3.18 | MIT OR Apache-2.0 |
| mime_guess | 2.0.5 | MIT |
| minimal-lexical | 0.2.1 | MIT/Apache-2.0 |
| miniz_oxide | 0.8.9 | MIT OR Zlib OR Apache-2.0 |
| miniz_oxide | 0.9.1 | MIT OR Zlib OR Apache-2.0 |
| mio | 1.2.5 | MIT |
| moxcms | 0.8.1 | BSD-3-Clause OR Apache-2.0 |
| multiversion_no_op | 1.0.0 | Apache-2.0 OR MIT |
| munge | 0.4.7 | MIT |
| munge_macro | 0.4.7 | MIT |
| n0-dns-resolver | 0.1.1 | MIT OR Apache-2.0 |
| n0-error | 1.0.3 | MIT OR Apache-2.0 |
| n0-error-macros | 1.0.3 | MIT OR Apache-2.0 |
| n0-future | 0.3.2 | MIT OR Apache-2.0 |
| n0-watcher | 1.0.1 | MIT OR Apache-2.0 |
| naga | 30.0.2 | MIT OR Apache-2.0 |
| naga-types | 30.0.2 | MIT OR Apache-2.0 |
| nalgebra | 0.34.2 | Apache-2.0 |
| nalgebra-macros | 0.3.0 | Apache-2.0 |
| netdev | 0.47.0 | MIT |
| netwatch | 0.20.2 | MIT OR Apache-2.0 |
| new_debug_unreachable | 1.0.6 | MIT |
| nix | 0.31.4 | MIT |
| no_std_io2 | 0.9.4 | Apache-2.0 OR MIT |
| nohash-hasher | 0.2.0 | Apache-2.0 OR MIT |
| nom | 7.1.3 | MIT |
| nom | 8.0.0 | MIT |
| nonmax | 0.5.5 | MIT OR Apache-2.0 |
| noop_proc_macro | 0.3.0 | MIT |
| noq | 1.5.0 | MIT OR Apache-2.0 |
| noq-proto | 1.5.0 | MIT OR Apache-2.0 |
| noq-udp | 1.5.0 | MIT OR Apache-2.0 |
| normpath | 1.5.2 | MIT OR Apache-2.0 |
| notify | 8.2.2 | CC0-1.0 |
| notify-types | 2.3.1 | MIT OR Apache-2.0 |
| num | 0.4.3 | MIT OR Apache-2.0 |
| num-bigint | 0.4.8 | MIT OR Apache-2.0 |
| num-bigint-dig | 0.8.6 | MIT/Apache-2.0 |
| num-complex | 0.4.6 | MIT OR Apache-2.0 |
| num-conv | 0.2.2 | MIT OR Apache-2.0 |
| num-derive | 0.4.2 | MIT OR Apache-2.0 |
| num-integer | 0.1.47 | MIT OR Apache-2.0 |
| num-iter | 0.1.46 | MIT OR Apache-2.0 |
| num-rational | 0.4.2 | MIT OR Apache-2.0 |
| num-traits | 0.2.19 | MIT OR Apache-2.0 |
| num_cpus | 1.17.0 | MIT OR Apache-2.0 |
| num_enum | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 |
| num_enum_derive | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 |
| objc | 0.2.7 | MIT |
| objc-sys | 0.3.5 | MIT |
| objc2 | 0.5.3 | MIT |
| objc2 | 0.6.5 | MIT |
| objc2-app-kit | 0.2.2 | MIT |
| objc2-app-kit | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-cloud-kit | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-data | 0.2.2 | MIT |
| objc2-core-data | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-foundation | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-graphics | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-image | 0.2.2 | MIT |
| objc2-core-image | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-services | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-text | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-video | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-encode | 4.1.0 | MIT |
| objc2-foundation | 0.2.2 | MIT |
| objc2-foundation | 0.3.2 | MIT |
| objc2-image-io | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-io-surface | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-metal | 0.2.2 | MIT |
| objc2-metal | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-quartz-core | 0.2.2 | MIT |
| objc2-quartz-core | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-security | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-system-configuration | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-user-notifications | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc_exception | 0.1.2 | MIT |
| object | 0.40.0 | Apache-2.0 OR MIT |
| oid-registry | 0.7.1 | MIT OR Apache-2.0 |
| oid-registry | 0.8.1 | MIT OR Apache-2.0 |
| once_cell | 1.21.4 | MIT OR Apache-2.0 |
| opaque-debug | 0.3.1 | MIT OR Apache-2.0 |
| open | 5.4.5 | MIT |
| option-ext | 0.2.0 | MPL-2.0 |
| ordered-float | 5.5.1 | MIT |
| papaya | 0.2.5 | MIT |
| parking | 2.2.1 | Apache-2.0 OR MIT |
| parking_lot | 0.12.5 | MIT OR Apache-2.0 |
| parking_lot_core | 0.9.12 | MIT OR Apache-2.0 |
| paste | 1.0.15 | MIT OR Apache-2.0 |
| pastey | 0.1.1 | MIT OR Apache-2.0 |
| pathfinder_geometry | 0.5.1 | MIT/Apache-2.0 |
| pathfinder_simd | 0.5.6 | MIT OR Apache-2.0 |
| pem | 3.0.6 | MIT |
| pem | 4.0.1 | MIT |
| pem-rfc7468 | 1.0.0 | Apache-2.0 OR MIT |
| percent-encoding | 2.3.2 | MIT OR Apache-2.0 |
| phf | 0.11.3 | MIT |
| phf_shared | 0.11.3 | MIT |
| pico-args | 0.5.0 | MIT |
| pin-project | 1.1.13 | Apache-2.0 OR MIT |
| pin-project-internal | 1.1.13 | Apache-2.0 OR MIT |
| pin-project-lite | 0.2.17 | Apache-2.0 OR MIT |
| piper | 0.2.5 | MIT OR Apache-2.0 |
| pkcs1 | 0.7.5 | Apache-2.0 OR MIT |
| pkcs8 | 0.10.2 | Apache-2.0 OR MIT |
| pkcs8 | 0.11.0 | Apache-2.0 OR MIT |
| plist | 1.10.4 | MIT |
| png | 0.17.16 | MIT OR Apache-2.0 |
| png | 0.18.1 | MIT OR Apache-2.0 |
| polling | 3.11.0 | Apache-2.0 OR MIT |
| pollster | 0.4.0 | Apache-2.0/MIT |
| polycool | 0.4.0 | MIT OR Apache-2.0 |
| polyval | 0.6.2 | Apache-2.0 OR MIT |
| portable-atomic | 1.15.0 | Apache-2.0 OR MIT |
| portmapper | 0.20.2 | MIT OR Apache-2.0 |
| postcard | 1.1.3 | MIT OR Apache-2.0 |
| postcard-derive | 0.2.2 | MIT OR Apache-2.0 |
| potential_utf | 0.1.6 | Unicode-3.0 |
| powerfmt | 0.2.1 | MIT OR Apache-2.0 |
| ppv-lite86 | 0.2.21 | MIT OR Apache-2.0 |
| precomputed-hash | 0.1.1 | MIT |
| presser | 0.3.1 | MIT OR Apache-2.0 |
| pretty_assertions | 1.4.1 | MIT OR Apache-2.0 |
| proc-macro-crate | 3.5.0 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| profiling | 1.0.18 | MIT OR Apache-2.0 |
| profiling-procmacros | 1.0.18 | MIT OR Apache-2.0 |
| ptr_meta | 0.3.2 | MIT |
| ptr_meta_derive | 0.3.2 | MIT |
| pxfm | 0.1.30 | BSD-3-Clause OR Apache-2.0 |
| qoi | 0.4.1 | MIT/Apache-2.0 |
| quick-error | 2.0.1 | MIT/Apache-2.0 |
| quick-xml | 0.42.0 | MIT |
| quick_cache | 0.6.24 | MIT |
| quinn-udp | 0.6.3 | MIT OR Apache-2.0 |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| rancor | 0.1.3 | MIT |
| rand | 0.10.4 | MIT OR Apache-2.0 |
| rand | 0.8.8 | MIT OR Apache-2.0 |
| rand | 0.9.5 | MIT OR Apache-2.0 |
| rand_chacha | 0.3.1 | MIT OR Apache-2.0 |
| rand_chacha | 0.9.0 | MIT OR Apache-2.0 |
| rand_core | 0.10.1 | MIT OR Apache-2.0 |
| rand_core | 0.6.4 | MIT OR Apache-2.0 |
| rand_core | 0.9.5 | MIT OR Apache-2.0 |
| rand_pcg | 0.10.3 | MIT OR Apache-2.0 |
| rand_xoshiro | 0.7.0 | MIT OR Apache-2.0 |
| rav1d | 1.1.0 | BSD-2-Clause |
| rav1e | 0.8.1 | BSD-2-Clause |
| ravif | 0.13.0 | BSD-3-Clause |
| raw-cpuid | 11.6.0 | MIT |
| raw-window-handle | 0.6.2 | MIT OR Apache-2.0 OR Zlib |
| raw-window-metal | 1.1.0 | MIT OR Apache-2.0 |
| rawpointer | 0.2.1 | MIT/Apache-2.0 |
| rayon | 1.12.0 | MIT OR Apache-2.0 |
| rayon-core | 1.13.0 | MIT OR Apache-2.0 |
| rcgen | 0.14.12 | MIT OR Apache-2.0 |
| read-fonts | 0.47.0 | MIT OR Apache-2.0 |
| ref-cast | 1.0.27 | MIT OR Apache-2.0 |
| ref-cast-impl | 1.0.27 | MIT OR Apache-2.0 |
| regex | 1.13.2 | MIT OR Apache-2.0 |
| regex-automata | 0.4.19 | MIT OR Apache-2.0 |
| regex-syntax | 0.8.12 | MIT OR Apache-2.0 |
| rend | 0.5.4 | MIT |
| renderdoc-sys | 1.1.0 | MIT OR Apache-2.0 |
| reqwest | 0.13.5 | MIT OR Apache-2.0 |
| resvg | 0.46.0 | Apache-2.0 OR MIT |
| rgb | 0.8.53 | MIT |
| ring | 0.17.14 | Apache-2.0 AND ISC |
| rkyv | 0.8.18 | MIT |
| rkyv_derive | 0.8.18 | MIT |
| ropey | 2.0.0-beta.1 | MIT OR Apache-2.0 |
| roxmltree | 0.21.2 | MIT OR Apache-2.0 |
| rsa | 0.9.10 | MIT OR Apache-2.0 |
| rtc | 0.21.4 | MIT/Apache-2.0 |
| rtc-crypto | 0.21.4 | MIT/Apache-2.0 |
| rtc-datachannel | 0.21.4 | MIT/Apache-2.0 |
| rtc-dtls | 0.21.4 | MIT/Apache-2.0 |
| rtc-ice | 0.21.4 | MIT/Apache-2.0 |
| rtc-interceptor | 0.21.4 | MIT/Apache-2.0 |
| rtc-mdns | 0.21.4 | MIT/Apache-2.0 |
| rtc-media | 0.21.4 | MIT/Apache-2.0 |
| rtc-rtcp | 0.21.4 | MIT/Apache-2.0 |
| rtc-rtp | 0.21.4 | MIT/Apache-2.0 |
| rtc-sctp | 0.21.4 | MIT/Apache-2.0 |
| rtc-sdp | 0.21.4 | MIT/Apache-2.0 |
| rtc-shared | 0.21.4 | MIT/Apache-2.0 |
| rtc-srtp | 0.21.4 | MIT/Apache-2.0 |
| rtc-stun | 0.21.4 | MIT/Apache-2.0 |
| rtc-turn | 0.21.4 | MIT/Apache-2.0 |
| rusqlite | 0.32.1 | MIT |
| rust-embed | 8.14.0 | MIT |
| rust-embed-impl | 8.14.0 | MIT |
| rust-embed-utils | 8.14.0 | MIT |
| rust-i18n | 4.2.4 | MIT |
| rust-i18n-macro | 4.2.4 | MIT |
| rust-i18n-support | 4.2.4 | MIT |
| rustc-demangle | 0.1.28 | MIT/Apache-2.0 |
| rustc-hash | 1.1.0 | Apache-2.0/MIT |
| rustc-hash | 2.1.3 | Apache-2.0 OR MIT |
| rusticata-macros | 4.1.0 | MIT/Apache-2.0 |
| rustix | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| rustls | 0.23.46 | Apache-2.0 OR ISC OR MIT |
| rustls-native-certs | 0.8.5 | Apache-2.0 OR ISC OR MIT |
| rustls-pki-types | 1.16.0 | MIT OR Apache-2.0 |
| rustls-platform-verifier | 0.7.1 | MIT OR Apache-2.0 |
| rustls-webpki | 0.103.17 | ISC |
| rustversion | 1.0.23 | MIT OR Apache-2.0 |
| rustybuzz | 0.20.1 | MIT |
| ryu | 1.0.23 | Apache-2.0 OR BSL-1.0 |
| safe_arch | 0.7.4 | Zlib OR Apache-2.0 OR MIT |
| same-file | 1.0.6 | Unlicense/MIT |
| sansio | 1.0.1 | MIT/Apache-2.0 |
| schemars | 1.2.3 | MIT |
| schemars_derive | 1.2.3 | MIT |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 |
| seahash | 4.1.0 | MIT |
| security-framework | 3.7.0 | MIT OR Apache-2.0 |
| security-framework-sys | 2.17.0 | MIT OR Apache-2.0 |
| seize | 0.5.1 | MIT |
| semver | 1.0.28 | MIT OR Apache-2.0 |
| serde | 1.0.229 | MIT OR Apache-2.0 |
| serde-saphyr | 1.3.0 | MIT OR Apache-2.0 |
| serde_bytes | 0.11.19 | MIT OR Apache-2.0 |
| serde_columnar | 0.3.14 | MIT OR Apache-2.0 |
| serde_columnar_derive | 0.3.7 | MIT OR Apache-2.0 |
| serde_core | 1.0.229 | MIT OR Apache-2.0 |
| serde_derive | 1.0.229 | MIT OR Apache-2.0 |
| serde_derive_internals | 0.30.0 | MIT OR Apache-2.0 |
| serde_json | 1.0.154 | MIT OR Apache-2.0 |
| serde_repr | 0.1.21 | MIT OR Apache-2.0 |
| serde_spanned | 0.6.9 | MIT OR Apache-2.0 |
| serde_urlencoded | 0.7.1 | MIT/Apache-2.0 |
| serdect | 0.4.3 | Apache-2.0 OR MIT |
| sha1 | 0.10.7 | MIT OR Apache-2.0 |
| sha1_smol | 1.0.1 | BSD-3-Clause |
| sha2 | 0.10.9 | MIT OR Apache-2.0 |
| sha2 | 0.11.1 | MIT OR Apache-2.0 |
| shellexpand | 3.1.2 | MIT/Apache-2.0 |
| signal-hook-registry | 1.4.8 | MIT OR Apache-2.0 |
| signature | 2.2.0 | Apache-2.0 OR MIT |
| signature | 3.0.0 | Apache-2.0 OR MIT |
| simba | 0.9.1 | Apache-2.0 |
| simd-adler32 | 0.3.10 | MIT |
| simd_helpers | 0.1.0 | MIT |
| simdutf8 | 0.1.5 | MIT OR Apache-2.0 |
| similar | 2.7.0 | Apache-2.0 |
| simple-dns | 0.13.1 | MIT |
| simplecss | 0.2.2 | Apache-2.0 OR MIT |
| siphasher | 1.0.4 | MIT OR Apache-2.0 |
| slab | 0.4.12 | MIT |
| slotmap | 1.1.1 | Zlib |
| smallvec | 1.16.6 | MIT OR Apache-2.0 |
| smol | 2.0.2 | Apache-2.0 OR MIT |
| smol_str | 0.3.7 | MIT OR Apache-2.0 |
| socket2 | 0.6.5 | MIT OR Apache-2.0 |
| sorted-index-buffer | 0.2.1 | MIT OR Apache-2.0 |
| spez | 0.1.2 | BSD-2-Clause |
| spin | 0.10.1 | MIT |
| spin | 0.9.9 | MIT |
| spirv | 0.4.0+sdk-1.4.341.0 | Apache-2.0 |
| spki | 0.7.3 | Apache-2.0 OR MIT |
| spki | 0.8.1 | Apache-2.0 OR MIT |
| stable_deref_trait | 1.2.1 | MIT OR Apache-2.0 |
| static_assertions | 1.1.0 | MIT OR Apache-2.0 |
| str_indices | 0.4.4 | MIT OR Apache-2.0 |
| strict-num | 0.1.1 | MIT |
| string_cache | 0.8.9 | MIT OR Apache-2.0 |
| strsim | 0.11.1 | MIT |
| strum | 0.26.3 | MIT |
| strum | 0.28.0 | MIT |
| strum_macros | 0.26.4 | MIT |
| strum_macros | 0.28.0 | MIT |
| substring | 1.4.5 | MIT OR Apache-2.0 |
| subtle | 2.6.1 | BSD-3-Clause |
| svg_fmt | 0.4.5 | MIT/Apache-2.0 |
| svgtypes | 0.16.2 | Apache-2.0 OR MIT |
| syn | 1.0.109 | MIT OR Apache-2.0 |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.10 | MIT OR Apache-2.0 |
| sync_wrapper | 1.0.2 | Apache-2.0 |
| synstructure | 0.13.2 | MIT |
| synstructure | 0.14.0 | MIT |
| sys-locale | 0.3.2 | MIT OR Apache-2.0 |
| system-configuration | 0.7.0 | MIT OR Apache-2.0 |
| system-configuration | 0.8.0 | MIT OR Apache-2.0 |
| system-configuration-sys | 0.6.0 | MIT OR Apache-2.0 |
| taffy | 0.15.0 | MIT |
| tempfile | 3.27.0 | MIT OR Apache-2.0 |
| tendril | 0.4.3 | MIT/Apache-2.0 |
| termcolor | 1.4.1 | Unlicense OR MIT |
| thiserror | 1.0.69 | MIT OR Apache-2.0 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| thiserror-impl | 1.0.69 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 |
| thread_local | 1.1.10 | MIT OR Apache-2.0 |
| thumbhash | 0.1.0 | MIT |
| tiff | 0.11.3 | MIT |
| time | 0.3.55 | MIT OR Apache-2.0 |
| time-core | 0.1.9 | MIT OR Apache-2.0 |
| time-macros | 0.2.32 | MIT OR Apache-2.0 |
| tiny-keccak | 2.0.2 | CC0-1.0 |
| tiny-skia | 0.11.4 | BSD-3-Clause |
| tiny-skia-path | 0.11.4 | BSD-3-Clause |
| tinystr | 0.8.5 | Unicode-3.0 |
| tinyvec | 1.13.3 | Zlib OR Apache-2.0 OR MIT |
| to_method | 1.1.0 | CC0-1.0 |
| tokio | 1.54.1 | MIT |
| tokio-macros | 2.7.2 | MIT |
| tokio-rustls | 0.26.6 | MIT OR Apache-2.0 |
| tokio-stream | 0.1.19 | MIT |
| tokio-util | 0.7.20 | MIT |
| tokio-websockets | 0.13.3 | MIT |
| toml | 0.8.23 | MIT OR Apache-2.0 |
| toml_datetime | 0.6.11 | MIT OR Apache-2.0 |
| toml_datetime | 1.1.3+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_edit | 0.22.27 | MIT OR Apache-2.0 |
| toml_edit | 0.25.19+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_parser | 1.1.5+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_write | 0.1.2 | MIT OR Apache-2.0 |
| tower | 0.5.3 | MIT |
| tower-http | 0.6.11 | MIT |
| tower-layer | 0.3.3 | MIT |
| tower-service | 0.3.3 | MIT |
| tracing | 0.1.44 | MIT |
| tracing-attributes | 0.1.31 | MIT |
| tracing-core | 0.1.36 | MIT |
| triomphe | 0.1.17 | MIT OR Apache-2.0 |
| try-lock | 0.2.5 | MIT |
| ttf-parser | 0.25.1 | MIT OR Apache-2.0 |
| twox-hash | 2.1.5 | MIT |
| typenum | 1.20.1 | MIT OR Apache-2.0 |
| unicase | 2.10.0 | MIT OR Apache-2.0 |
| unicode-bidi | 0.3.18 | MIT OR Apache-2.0 |
| unicode-bidi-mirroring | 0.4.0 | MIT/Apache-2.0 |
| unicode-ccc | 0.4.0 | MIT/Apache-2.0 |
| unicode-id | 0.3.7 | MIT OR Apache-2.0 |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-linebreak | 0.1.5 | Apache-2.0 |
| unicode-properties | 0.1.3 | MIT/Apache-2.0 |
| unicode-script | 0.5.9 | MIT OR Apache-2.0 |
| unicode-segmentation | 1.13.3 | MIT OR Apache-2.0 |
| unicode-vo | 0.1.0 | MIT/Apache-2.0 |
| unicode-width | 0.2.3 | MIT OR Apache-2.0 |
| unicode-xid | 0.2.6 | MIT OR Apache-2.0 |
| universal-hash | 0.5.1 | MIT OR Apache-2.0 |
| untrusted | 0.9.0 | ISC |
| url | 2.5.8 | MIT OR Apache-2.0 |
| usvg | 0.46.0 | Apache-2.0 OR MIT |
| utf-8 | 0.7.6 | MIT OR Apache-2.0 |
| utf8_iter | 1.1.0 | Apache-2.0 OR MIT |
| utf_types | 1.0.0 | Apache-2.0 OR MIT |
| uuid | 1.29.3 | Apache-2.0 OR MIT |
| v_frame | 0.3.9 | BSD-2-Clause |
| waker-fn | 1.2.0 | Apache-2.0 OR MIT |
| walkdir | 2.5.0 | Unlicense/MIT |
| want | 0.3.2 | MIT |
| wasm-bindgen | 0.2.130 | MIT OR Apache-2.0 |
| wasm-bindgen-macro | 0.2.130 | MIT OR Apache-2.0 |
| wasm-bindgen-macro-support | 0.2.130 | MIT OR Apache-2.0 |
| wasm-bindgen-shared | 0.2.130 | MIT OR Apache-2.0 |
| wayland-sys | 0.31.11 | MIT |
| web-time | 1.1.0 | MIT OR Apache-2.0 |
| webpki-roots | 1.0.12 | CDLA-Permissive-2.0 |
| webrtc | 0.21.4 | MIT/Apache-2.0 |
| weezl | 0.1.12 | MIT OR Apache-2.0 |
| wgpu | 30.0.1 | MIT OR Apache-2.0 |
| wgpu-core | 30.0.2 | MIT OR Apache-2.0 |
| wgpu-core-deps-apple | 30.0.2 | MIT OR Apache-2.0 |
| wgpu-hal | 30.0.2 | MIT OR Apache-2.0 |
| wgpu-naga-bridge | 30.0.2 | MIT OR Apache-2.0 |
| wgpu-types | 30.0.2 | MIT OR Apache-2.0 |
| wide | 0.7.33 | Zlib OR Apache-2.0 OR MIT |
| winnow | 0.7.15 | MIT |
| winnow | 1.0.5 | MIT |
| writeable | 0.6.4 | Unicode-3.0 |
| x509-parser | 0.16.0 | MIT OR Apache-2.0 |
| x509-parser | 0.18.1 | MIT OR Apache-2.0 |
| xml-rs | 0.8.29 | MIT |
| xml5ever | 0.18.1 | MIT OR Apache-2.0 |
| xmltree | 0.10.3 | MIT |
| xmlwriter | 0.1.0 | MIT |
| xxhash-rust | 0.8.21 | BSL-1.0 |
| y4m | 0.8.0 | MIT |
| yansi | 1.0.1 | MIT OR Apache-2.0 |
| yasna | 0.6.0 | MIT OR Apache-2.0 |
| yoke | 0.8.4 | Unicode-3.0 |
| yoke-derive | 0.8.4 | Unicode-3.0 |
| zed-font-kit | 0.14.1-zed | MIT OR Apache-2.0 |
| zeno | 0.3.3 | Apache-2.0 OR MIT |
| zerocopy | 0.7.35 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerocopy | 0.8.63 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerocopy-derive | 0.7.35 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerocopy-derive | 0.8.63 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerofrom | 0.1.8 | Unicode-3.0 |
| zerofrom-derive | 0.1.8 | Unicode-3.0 |
| zeroize | 1.9.2 | Apache-2.0 OR MIT |
| zeroize_derive | 1.5.0 | Apache-2.0 OR MIT |
| zerotrie | 0.2.5 | Unicode-3.0 |
| zerovec | 0.11.9 | Unicode-3.0 |
| zerovec-derive | 0.11.7 | Unicode-3.0 |
| zip | 2.6.1 | MIT |
| zlib-rs | 0.6.8 | Zlib |
| zmij | 1.0.23 | MIT |
| zopfli | 0.8.4 | Apache-2.0 |
| zune-core | 0.5.3 | MIT OR Apache-2.0 OR Zlib |
| zune-inflate | 0.2.54 | MIT OR Apache-2.0 OR Zlib |
| zune-jpeg | 0.5.15 | MIT OR Apache-2.0 OR Zlib |
<!-- END GENERATED RUST TABLE -->
