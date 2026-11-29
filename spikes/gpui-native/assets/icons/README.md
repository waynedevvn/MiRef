# MiRef UI Icons

Extracted verbatim from the MiRef design mockups (127 distinct icons, deduplicated).
All stroke icons use `viewBox="0 0 24 24"`, `stroke="currentColor"`, `stroke-width="1.65"`,
`stroke-linecap="round"`, and `stroke-linejoin="round"` matching `.ico` in `tokens.css`.

The markup toolbar icons below are not from those designs: they are drawn for the macOS
Preview–parity markup UI and are shared by desktop GPUI and the web shell through
`spikes/gpui-native/build.rs` and the Vite `publicDir`:

- Shapes: `shape-{line,arrow,rect,rounded-rect,ellipse,speech-bubble,star,polygon}.svg`
- Line width previews: `width-{1,2,4,6,9,14,22}.svg`
- Stroke styles: `stroke-{solid,dashed,dotted,sketchy}.svg`
- Arrow ends: `heads-{none,start,end,both}.svg`
- No fill swatch: `fill-none.svg`; drop shadow: `shadow.svg`
- Adjust Color (levels curve over a baseline): `adjust-color.svg`

| File | ViewBox | Stroke | Demo Elements | Demo Screens |
| --- | --- | --- | --- | --- |
| `alert-triangle.svg` | `0 0 24 24` | 1.65 | Conversion warnings | 37-import-pur.html |
| `align-bottom.svg` | `0 0 24 24` | 1.65 | Align bottom | 19-main-menu.html, 25-arrange.html |
| `align-center-h.svg` | `0 0 24 24` | 1.65 | Centre horizontally | 19-main-menu.html, 25-arrange.html |
| `align-center-v.svg` | `0 0 24 24` | 1.65 | Centre vertically | 19-main-menu.html, 25-arrange.html |
| `align-left.svg` | `0 0 24 24` | 1.65 | Align left | 19-main-menu.html, 25-arrange.html |
| `align-right.svg` | `0 0 24 24` | 1.65 | Align right | 19-main-menu.html, 25-arrange.html |
| `align-top.svg` | `0 0 24 24` | 1.65 | Align top | 19-main-menu.html, 25-arrange.html |
| `arrange-column.svg` | `0 0 24 24` | 1.65 | Equal height, Column | 19-main-menu.html, 25-arrange.html |
| `arrange-grid.svg` | `0 0 24 24` | 1.65 | Arrange, Grid | 25-arrange.html |
| `arrange-pack.svg` | `0 0 24 24` | 1.65 | Equal area, Pack selection, Pack | 19-main-menu.html, 25-arrange.html |
| `arrange-fit.svg` | `0 0 24 24` | 1.65 | Smart fit | 25-arrange.html |
| `arrange-justify.svg` | `0 0 24 24` | 1.65 | Justified rows | 25-arrange.html |
| `arrange-row.svg` | `0 0 24 24` | 1.65 | Equal width, Row | 19-main-menu.html, 25-arrange.html |
| `aspect-ratio.svg` | `0 0 24 24` | 1.65 | Keep aspect ratio | 15-selection-image.html, 18-context-menu.html, 23-media-player.html |
| `attach-link.svg` | `0 0 24 24` | 1.65 | Attach link | 15-selection-image.html |
| `boards-grid.svg` | `0 0 24 24` | 1.65 | Your boards | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `brand-mark.svg` | `0 0 24 24` | 1.65 | .studio-mark, .brand-emblem | 01-home.html, 02-home-empty.html, 05-about.html, 10-board.html (+17) |
| `bring-front.svg` | `0 0 24 24` | 1.65 | Bring to front | 18-context-menu.html |
| `check.svg` | `0 0 24 24` | 1.65 | Done, Approve, .m-check, svg (+1) | 16-selection-text.html, 18-context-menu.html, 24-crop-rotate.html, 25-arrange.html (+2) |
| `chevron-down.svg` | `0 0 24 24` | 1.65 | svg, .tnum | 03-settings.html, 16-selection-text.html, 17-properties.html, 25-arrange.html (+1) |
| `chevron-left.svg` | `0 0 24 24` | 1.65 | Previous slide | 14-slideshow.html |
| `chevron-right.svg` | `0 0 24 24` | 1.65 | Next slide, .m-sub, svg | 14-slideshow.html, 19-main-menu.html, 26-empty-board.html, 36-import-media.html |
| `chevron-up.svg` | `0 0 24 24` | 1.65 | svg | 32-share-owner.html |
| `close.svg` | `0 0 24 24` | 1.65 | Close settings, Close shortcuts, Close about, Exit overlay (+18) | 03-settings.html, 04-shortcuts.html, 05-about.html, 13-overlay-mode.html (+16) |
| `comment.svg` | `0 0 24 24` | 1.65 | Board comments, Comments, Comment & highlight, Board comments (2) | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `crop.svg` | `0 0 24 24` | 1.65 | .host-tool-dot, Crop image, Crop video, Crop mode active | 13-overlay-mode.html, 15-selection-image.html, 17-properties.html, 18-context-menu.html (+2) |
| `cursor-grab.svg` | `0 0 24 24` | 1.5 | .grab-cursor | 11-board-working.html |
| `distribute-h.svg` | `0 0 24 24` | 1.65 | Distribute horizontally | 19-main-menu.html, 25-arrange.html |
| `distribute-v.svg` | `0 0 24 24` | 1.65 | Distribute vertically | 19-main-menu.html, 25-arrange.html |
| `download.svg` | `0 0 24 24` | 1.65 | Download original | 01-home.html |
| `duplicate.svg` | `0 0 24 24` | 1.65 | Duplicate, Paste, Copy invite link, Copy link | 18-context-menu.html, 32-share-owner.html, 35-lan.html |
| `error-circle.svg` | `0 0 24 24` | 1.65 | .err-ico | 27-busy-update.html |
| `external-link.svg` | `0 0 24 24` | 1.65 | svg, .option-icon | 17-properties.html, 36-import-media.html |
| `eye.svg` | `0 0 24 24` | 1.65 | Exit focus mode | 12-focus-mode.html |
| `eyedropper-compact.svg` | `0 0 24 24` | 1.65 | Eyedropper | 34-access-alerts.html, 38-toasts.html |
| `file-report.svg` | `0 0 24 24` | 1.65 | .report-ico | 01-home.html |
| `fit-all.svg` | `0 0 24 24` | 1.65 | Fit assets, Reset to raw size, Fit all, Equal size | 13-overlay-mode.html, 18-context-menu.html, 19-main-menu.html, 25-arrange.html |
| `flip-horizontal.svg` | `0 0 24 24` | 1.65 | Flip horizontally | 15-selection-image.html, 17-properties.html, 18-context-menu.html |
| `flip-vertical.svg` | `0 0 24 24` | 1.65 | Flip vertically | 17-properties.html, 18-context-menu.html |
| `focus-mode.svg` | `0 0 24 24` | 1.65 | Focus mode | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `folder-open.svg` | `0 0 24 24` | 1.65 | Open board file | 01-home.html, 02-home-empty.html |
| `grayscale.svg` | `0 0 24 24` | 1.65 | Grayscale | 15-selection-image.html, 18-context-menu.html, 23-media-player.html |
| `grip-horizontal.svg` | `0 0 24 24` | 1.65 | Drag overlay window, .col-handle-pill | 13-overlay-mode.html, 20-table.html |
| `grip-vertical.svg` | `0 0 24 24` | 1.65 | Row 1 actions, Row 2 actions, Row 3 actions, Row 4 actions (+2) | 20-table.html, 21-comments.html |
| `group.svg` | `0 0 24 24` | 1.65 | Group selection | 25-arrange.html |
| `help-circle.svg` | `0 0 24 24` | 1.65 | Keyboard shortcuts | 01-home.html, 02-home-empty.html |
| `history.svg` | `0 0 24 24` | 1.65 | Version history | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `hourglass.svg` | `0 0 24 24` | 1.65 | .wait-icon, .alert-ico | 33-share-guest-waiting.html, 34-access-alerts.html |
| `import-media.svg` | `0 0 24 24` | 1.65 | Import media, Import media…, ghost_ship_moonlight_v04.png, ghost_captain_silhouette.png (+8) | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+14) |
| `info-circle.svg` | `0 0 24 24` | 1.65 | Note font "Comic Neue" is not installed , 2 nested PureRef groups were flattened t, Image "lantern_glow_ref.tiff" was conver, Canvas background colour (#1e1e1e) was p (+1) | 37-import-pur.html, 38-toasts.html |
| `lan-wifi.svg` | `0 0 24 24` | 1.65 | Direct peer-to-peer sync, Direct peer-to-peer connection active | 31-share-signed-out.html, 35-lan.html |
| `layers.svg` | `0 0 24 24` | 1.65 | Layers and pages, Stack, Layers & pages | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `lock.svg` | `0 0 24 24` | 1.65 | Lock, Unlock ghost_captain_silhouette.png, Unlock HUD layout study, Lock selection | 15-selection-image.html, 18-context-menu.html, 20-table.html, 22-layers.html (+2) |
| `loop.svg` | `0 0 24 24` | 1.65 | Loop playback | 23-media-player.html |
| `menu.svg` | `0 0 24 24` | 1.65 | App menu | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `minus.svg` | `0 0 24 24` | 1.65 | Zoom out, Decrease font size | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `more.svg` | `0 0 24 24` | 1.65 | More actions | 15-selection-image.html, 16-selection-text.html, 20-table.html, 23-media-player.html (+1) |
| `overlay-mode.svg` | `0 0 24 24` | 1.65 | Overlay mode | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `pause.svg` | `0 0 24 24` | 1.65 | Playing, Pause media | 23-media-player.html |
| `peer-cursor.svg` | `0 0 18 18` | 1.2 | Ana Nguyen, Minh Le, .ctx-pointer | 10-board.html, 11-board-working.html, 18-context-menu.html, 20-table.html |
| `pin.svg` | `0 0 24 24` | 1.65 | Always on top, Pin | 13-overlay-mode.html, 18-context-menu.html |
| `pin-board.svg` | `0 0 24 24` | 1.65 | Unpin 9682 Art direction, Pin Pirate Ghost Ship, Pin Mythic Olympus, Pinned | 01-home.html |
| `pixel-sharp.svg` | `0 0 24 24` | 1.65 | Pixel-art sharp | 15-selection-image.html, 17-properties.html |
| `play.svg` | `0 0 24 24` | 1.65 | Play video, .fan-card c2 | 17-properties.html, 26-empty-board.html |
| `play-filled.svg` | `0 0 24 24` | fill | svg | 10-board.html, 11-board-working.html, 12-focus-mode.html, 15-selection-image.html (+4) |
| `plus.svg` | `0 0 24 24` | 1.65 | New board, Add page, Zoom in, Increase font size (+1) | 01-home.html, 02-home-empty.html, 10-board.html, 11-board-working.html (+15) |
| `profile.svg` | `0 0 24 24` | 1.65 | Profile | 03-settings.html |
| `reaction-flame.svg` | `0 0 24 24` | 1.65 | Flame | 18-context-menu.html |
| `reaction-heart.svg` | `0 0 24 24` | 1.65 | Love | 18-context-menu.html |
| `reaction-question.svg` | `0 0 24 24` | 1.65 | Question | 18-context-menu.html |
| `reaction-star.svg` | `0 0 24 24` | 1.65 | Star | 18-context-menu.html |
| `redo.svg` | `0 0 24 24` | 1.65 | Redo | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `refresh.svg` | `0 0 24 24` | 1.65 | Restart to update | 05-about.html |
| `replace-media.svg` | `0 0 24 24` | 1.65 | Replace media | 15-selection-image.html, 23-media-player.html |
| `reset.svg` | `0 0 24 24` | 1.65 | Restart from beginning, Reset transform, Restore this version | 23-media-player.html, 25-arrange.html, 30-versions.html |
| `retry.svg` | `0 0 24 24` | 1.65 | Retry | 27-busy-update.html |
| `save.svg` | `0 0 24 24` | 1.65 | Local-first history | 31-share-signed-out.html |
| `search.svg` | `0 0 24 24` | 1.65 | .search-box, .filter-box | 01-home.html, 04-shortcuts.html |
| `search-panel.svg` | `0 0 24 24` | 1.65 | .lp-search (Layers filter) | 22-layers.html |
| `send-back.svg` | `0 0 24 24` | 1.65 | Send to back | 18-context-menu.html |
| `settings.svg` | `0 0 24 24` | 1.65 | Settings | 01-home.html, 02-home-empty.html |
| `shield-alert.svg` | `0 0 24 24` | 1.65 | Protected, .alert-ico | 30-versions.html, 38-toasts.html |
| `shield-check.svg` | `0 0 24 24` | 1.65 | Owner-controlled access | 31-share-signed-out.html |
| `shuffle.svg` | `0 0 24 24` | 1.65 | Shuffle slideshow | 14-slideshow.html |
| `sign-in.svg` | `0 0 24 24` | 1.65 | Sign in with Google | 31-share-signed-out.html |
| `sliders.svg` | `0 0 24 24` | 1.65 | Canvas, Properties, Image settings, Settings… | 03-settings.html, 15-selection-image.html, 16-selection-text.html, 18-context-menu.html (+3) |
| `snap-grid.svg` | `0 0 24 24` | 1.65 | Snap to grid | 11-board-working.html |
| `sparkle.svg` | `0 0 24 24` | 1.65 | Demo board | 01-home.html |
| `spinner.svg` | `0 0 24 24` | 2 | Background import progress | 27-busy-update.html |
| `switch-type.svg` | `0 0 24 24` | 1.65 | Switch type | 16-selection-text.html |
| `table-add-col.svg` | `0 0 24 24` | 1.65 | Add column right | 20-table.html |
| `table-add-row.svg` | `0 0 24 24` | 1.65 | Add row below | 20-table.html |
| `table-autofit.svg` | `0 0 24 24` | 1.65 | Auto-fit row heights | 20-table.html |
| `table-del-col.svg` | `0 0 24 24` | 1.65 | Delete column | 20-table.html |
| `table-del-row.svg` | `0 0 24 24` | 1.65 | Delete row | 20-table.html |
| `table-header-col.svg` | `0 0 24 24` | 1.65 | Header column | 20-table.html |
| `table-header-row.svg` | `0 0 24 24` | 1.65 | Header row | 20-table.html |
| `text-align-center.svg` | `0 0 24 24` | 1.65 | Align centre | 16-selection-text.html |
| `text-align-justify.svg` | `0 0 24 24` | 1.65 | Justify | 16-selection-text.html |
| `text-align-left.svg` | `0 0 24 24` | 1.65 | Align left | 16-selection-text.html |
| `text-align-right.svg` | `0 0 24 24` | 1.65 | Align right | 16-selection-text.html |
| `text-bold.svg` | `0 0 24 24` | 1.65 | Bold | 16-selection-text.html |
| `text-highlight.svg` | `0 0 24 24` | 1.65 | Text highlight | 16-selection-text.html |
| `text-italic.svg` | `0 0 24 24` | 1.65 | Italic | 16-selection-text.html |
| `text-list.svg` | `0 0 24 24` | 1.65 | Bullet list | 16-selection-text.html |
| `text-strike.svg` | `0 0 24 24` | 1.65 | Strikethrough | 16-selection-text.html |
| `text-underline.svg` | `0 0 24 24` | 1.65 | Underline | 16-selection-text.html |
| `tool-chip.svg` | `0 0 24 24` | 1.65 | Tag chip, dark-fantasy, Save version, Named | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+14) |
| `tool-connector.svg` | `0 0 24 24` | 1.65 | Connector | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-draw.svg` | `0 0 24 24` | 1.65 | Drawing & text, Draw, .host-tool-dot on, Annotate image (+1) | 03-settings.html, 10-board.html, 11-board-working.html, 13-overlay-mode.html (+15) |
| `tool-ellipse.svg` | `0 0 24 24` | 1.65 | Ellipse | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-eyedropper.svg` | `0 0 24 24` | 1.65 | Eyedropper, .host-tool-dot, Pick screen colour | 10-board.html, 11-board-working.html, 13-overlay-mode.html, 15-selection-image.html (+12) |
| `tool-frame.svg` | `0 0 24 24` | 1.65 | Frame, Wrap in frame, HUD layout study | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-hand.svg` | `0 0 24 24` | 1.65 | Hand, .host-tool-dot | 10-board.html, 11-board-working.html, 13-overlay-mode.html, 15-selection-image.html (+14) |
| `tool-note.svg` | `0 0 24 24` | 1.65 | Sticky note, Lighting direction | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-page.svg` | `0 0 24 24` | 1.65 | Page, Concept BG, Symbols, UI & HUD | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-rectangle.svg` | `0 0 24 24` | 1.65 | Rectangle, .host-tool-dot | 10-board.html, 11-board-working.html, 13-overlay-mode.html, 15-selection-image.html (+14) |
| `tool-select.svg` | `0 0 24 24` | 1.65 | Navigation, Select, .host-tool-dot | 03-settings.html, 10-board.html, 11-board-working.html, 13-overlay-mode.html (+15) |
| `tool-sticker.svg` | `0 0 24 24` | 1.65 | Reaction sticker, Reaction sticker… | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-swatch.svg` | `0 0 24 24` | 1.65 | Colour swatch, Deep sea (#18364a), Ghost teal (#4cc390) | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-table.svg` | `0 0 24 24` | 1.65 | Table, Asset delivery tracker | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `tool-text.svg` | `0 0 24 24` | 1.65 | Text, Edit filename, Keyboard shortcuts | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `trash.svg` | `0 0 24 24` | 1.65 | Delete, Delete row | 18-context-menu.html, 20-table.html |
| `undo.svg` | `0 0 24 24` | 1.65 | Undo | 10-board.html, 11-board-working.html, 15-selection-image.html, 16-selection-text.html (+13) |
| `unlock.svg` | `0 0 24 24` | 1.65 | Lock Concept BG, Lock ghost_ship_moonlight_v04.png, Lock Lighting direction, Lock kraken_spirit_key.png (+10) | 22-layers.html |
| `upload.svg` | `0 0 24 24` | 1.65 | .drop-ico-box | 26-empty-board.html |
| `user-minus.svg` | `0 0 24 24` | 1.65 | Remove Ana Nguyen, Remove Minh Le, Remove Linh Vo | 32-share-owner.html |
| `user-plus.svg` | `0 0 24 24` | 1.65 | .signin-icon, .alert-ico | 31-share-signed-out.html, 34-access-alerts.html |
| `version-commit.svg` | `0 0 24 24` | 1.65 | e81b3d0 | 30-versions.html |
| `volume.svg` | `0 0 24 24` | 1.65 | Mute audio | 23-media-player.html |
