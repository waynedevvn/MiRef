const releaseState = document.querySelector("#release-state");
const requiredFields = ["version", "published_at", "url", "size", "sha256", "changelog_url"];

function formatDate(value) {
  const date = new Date(value);
  return Number.isNaN(date.valueOf()) ? "—" : new Intl.DateTimeFormat("en", { dateStyle: "medium" }).format(date);
}

function formatBytes(value) {
  return Number.isFinite(value) && value > 0 ? `${(value / 1048576).toFixed(1)} MB` : "—";
}

function setText(selector, value) {
  const element = document.querySelector(selector);
  if (element) element.textContent = value;
}

function highlightDownloadForDevice() {
  const mac = /Macintosh|Mac OS X|iPhone|iPad|iPod/i.test(navigator.userAgent);
  const recommended = document.querySelector(mac ? "#macos-download" : "#windows-download");
  const other = document.querySelector(mac ? "#windows-download" : "#macos-download");
  const actions = document.querySelector(".hero-actions");
  if (actions && recommended && other) {
    actions.insertBefore(recommended, other);
  }
  recommended?.classList.add("button-primary", "is-recommended");
  recommended?.classList.remove("button-secondary");
  other?.classList.add("button-secondary");
  other?.classList.remove("button-primary", "is-recommended");
  document.documentElement.dataset.platform = mac ? "macos" : "windows";
  const release = document.querySelector(".release-actions");
  const first = release?.querySelector(`[data-download="${mac ? "macos" : "windows"}"]`);
  const second = release?.querySelector(`[data-download="${mac ? "windows" : "macos"}"]`);
  if (first && second) {
    release.insertBefore(first, second);
    first.className = "button button-primary";
    second.className = "button button-secondary";
  }
}

function unavailable() {
  setText("#hero-version", "release unavailable");
  const label = document.querySelector(".release-label");
  if (label) label.hidden = true;
  setText("#changelog-list", "The latest release could not be checked. Refresh the page to try again.");
  releaseState?.classList.add("is-unavailable");
}

function setDownload(platform, url) {
  document.querySelectorAll(`#${platform}-download, [data-download="${platform}"]`).forEach((link) => { link.href = url; });
}

/* The release line under the download buttons: version, date and size, nothing more. */
async function loadChangelog(manifest) {
  const container = document.querySelector("#changelog-list");
  if (!container || !manifest.changelog_url) return;
  const version = String(manifest.version).replace(/-beta\.(\d+)$/, " Beta $1");
  container.textContent = `Version ${version}, published ${formatDate(manifest.published_at)}, ${formatBytes(Number(manifest.size))}`;
}

function validateManifest(manifest) {
  if (!manifest || requiredFields.some((field) => field !== "size" && (typeof manifest[field] !== "string" || !manifest[field].trim()))) throw new Error("manifest incomplete");
  if (typeof manifest.size !== "number" || !Number.isFinite(manifest.size) || manifest.size <= 0 || !/^[a-f0-9]{64}$/i.test(manifest.sha256)) throw new Error("manifest invalid");
  for (const field of ["url", "changelog_url"]) {
    if (new URL(manifest[field]).protocol !== "https:") throw new Error("manifest URL invalid");
  }
}

/* Windows first installs use the setup.exe when the feed names one; the zip stays the update payload. */
function downloadUrl(manifest) {
  try {
    if (typeof manifest.installer_url === "string" && new URL(manifest.installer_url).protocol === "https:") return manifest.installer_url;
  } catch { /* fall back to the archive */ }
  return manifest.url;
}

async function loadMacRelease() {
  try {
    const response = await fetch("/update-macos.json", { cache: "no-store" });
    if (!response.ok) return;
    const manifest = await response.json();
    validateManifest(manifest);
    if (manifest.platform !== "macos-universal" || !Number.isSafeInteger(manifest.build) || manifest.build <= 0) return;
    setDownload("macos", manifest.url);
  } catch { /* Keep the last published installer link available offline. */ }
}

async function loadRelease() {
  try {
    const response = await fetch("/update.json", { cache: "no-store" });
    if (!response.ok) throw new Error("manifest unavailable");
    const manifest = await response.json();
    validateManifest(manifest);
    setText("#hero-version", `v${manifest.version}`);
    setDownload("windows", downloadUrl(manifest));
    await loadChangelog(manifest);
  } catch { unavailable(); }
}

/* A beta is a separate download: the signed update feeds stay with the stable app. */
async function loadBeta() {
  try {
    const response = await fetch("/beta.json", { cache: "no-store" });
    if (!response.ok) return false;
    const beta = await response.json();
    const builds = ["macos", "windows"]
      .filter((platform) => beta[platform])
      .map((platform) => ({ platform, manifest: { ...beta, ...beta[platform] } }));
    if (!builds.length) return false;
    builds.forEach(({ manifest }) => validateManifest(manifest));
    builds.forEach(({ platform, manifest }) => setDownload(platform, downloadUrl(manifest)));
    setText(".release-label", "Beta release ");
    setText("#hero-version", `v${beta.version}`);
    await loadChangelog(builds[0].manifest);
    return true;
  } catch {
    return false;
  }
}

highlightDownloadForDevice();
loadBeta().then((found) => {
  if (found) return;
  loadRelease();
  loadMacRelease();
});

/* Homepage board: theme, example switcher, draggable references and the sync demo. */
const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)").matches;

function themedAsset(path, theme = document.documentElement.dataset.theme) {
  return path.replace(/(-light)?\.svg(?=\?|$)/, theme === "light" ? "-light.svg" : ".svg");
}

function applyThemedImages(theme) {
  document.querySelectorAll('img[src*="/assets/gallery-"]').forEach((image) => {
    const next = themedAsset(image.getAttribute("src"), theme);
    if (next !== image.getAttribute("src")) image.src = next;
  });
}

/* The shared theme switch owns the choice and the storage. The homepage also
   swaps its gallery artwork for the light-theme files when the theme changes. */
document.addEventListener("miref:themechange", (event) => applyThemedImages(event.detail.theme));
applyThemedImages(document.documentElement.dataset.theme);

/* The app's rotate cursor: a short arc with an arrowhead at each end, turned to the edge being dragged. */
const ROTATE_EDGE_OFFSET = { top: 0, right: 90, bottom: 180, left: 270 };
const rotateCursors = new Map();
function rotateCursor(angle) {
  const step = Math.round((((angle % 360) + 360) % 360) / 15) * 15 % 360;
  if (!rotateCursors.has(step)) {
    const shape = '<path d="M-5.4 .77A8.4 8.4 0 0 1 5.4 .77"/><path d="M7.7 2.69 6.2-2.22 2.6 2.07Z" class="h"/><path d="M-7.7 2.69-6.2-2.22-2.6 2.07Z" class="h"/>';
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="-12 -12 24 24"><g transform="rotate(${step})" fill="none" stroke-linejoin="round">`
      + `<g stroke="#fff" stroke-width="3.4" fill="#fff">${shape.replace(/ class="h"/g, "")}</g>`
      + `<g stroke="#141414" stroke-width="1.9">${shape.replace(/ class="h"/g, ' fill="#141414" stroke-width="0"')}</g></g></svg>`;
    rotateCursors.set(step, `url("data:image/svg+xml,${encodeURIComponent(svg)}") 12 12, crosshair`);
  }
  return rotateCursors.get(step);
}

function setupBoard() {
  const sheet = document.querySelector("[data-board]");
  const stage = sheet?.querySelector("[data-stage]");
  if (!stage) return;
  const layer = stage.querySelector("[data-selection]");
  const marquee = stage.querySelector("[data-marquee]");
  const statusLine = document.querySelector("[data-board-status]");
  const items = [...stage.querySelectorAll("[data-item]")];
  const byId = new Map(items.map((el) => [el.dataset.item, el]));
  const control = (name) => document.querySelector(`[data-action="${name}"]`);
  const coarse = matchMedia("(hover: none), (pointer: coarse)");
  const MIN_SCALE = 0.25, MAX_SCALE = 4, MIN_ZOOM = 0.25, MAX_ZOOM = 4, HISTORY_LIMIT = 100;

  const textOf = (el) => el.querySelector("[data-text]");
  const state = new Map(items.map((el, index) => [el.dataset.item, {
    x: 0, y: 0, s: 1, r: Number(el.dataset.rotate || 0), z: index + 1, del: false,
    text: textOf(el)?.textContent ?? null,
  }]));
  const snapshot = () => JSON.stringify([...state]);
  const initial = snapshot();
  let history = [initial], cursor = 0, selected = new Set(), boxKey = "";
  let view = { zoom: 1, x: 0, y: 0 }, gesture = null, editing = null, spaceHeld = false, pressed = false, suppressClick = false;
  let top = items.length;

  const label = (id) => byId.get(id).dataset.label;
  const say = (message) => { if (statusLine) statusLine.textContent = message; };
  const clamp = (value, low, high) => Math.min(high, Math.max(low, value));

  function paint(id) {
    const el = byId.get(id), item = state.get(id);
    el.style.setProperty("--dx", `${item.x}px`);
    el.style.setProperty("--dy", `${item.y}px`);
    el.style.setProperty("--r", `${item.r}deg`);
    el.style.setProperty("--s", String(item.s));
    el.style.zIndex = String(item.z);
    el.classList.toggle("is-deleted", item.del);
    el.classList.toggle("is-selected", selected.has(id));
    el.inert = item.del;
    el.tabIndex = item.del ? -1 : 0;
    const text = textOf(el);
    if (text && item.text !== null && text.textContent !== item.text) text.textContent = item.text;
  }

  function layout(id) {
    const el = byId.get(id), item = state.get(id);
    let left = 0, top = 0, node = el;
    while (node && node !== stage) { left += node.offsetLeft; top += node.offsetTop; node = node.offsetParent; }
    const w = el.offsetWidth, h = el.offsetHeight;
    return { w, h, cx: left + w / 2 + item.x, cy: top + h / 2 + item.y };
  }

  function drawSelection() {
    const ids = [...selected];
    const key = ids.join("|");
    if (key !== boxKey) {
      boxKey = key;
      layer.replaceChildren(...ids.map(() => {
        const box = document.createElement("div");
        box.className = "sel-box";
        if (ids.length === 1) {
          for (const name of ["nw", "ne", "sw", "se"]) {
            const handle = document.createElement("span");
            handle.className = "sel-handle";
            handle.dataset.handle = name;
            box.append(handle);
          }
          // As in the app: rotate from just outside each edge's middle; the cursor shows the turn.
          for (const edge of ["top", "right", "bottom", "left"]) {
            const zone = document.createElement("span");
            zone.className = "rot-zone";
            zone.dataset.handle = "rotate";
            zone.dataset.edge = edge;
            box.append(zone);
          }
          const hud = document.createElement("span");
          hud.className = "angle-hud";
          box.append(hud);
        }
        return box;
      }));
    }
    ids.forEach((id, index) => {
      const box = layer.children[index], item = state.get(id), place = layout(id);
      const w = place.w * item.s, h = place.h * item.s;
      box.style.width = `${w}px`;
      box.style.height = `${h}px`;
      box.style.transform = `translate(${place.cx - w / 2}px, ${place.cy - h / 2}px) rotate(${item.r}deg)`;
      box.querySelectorAll(".rot-zone").forEach((zone) => {
        zone.style.cursor = rotateCursor(item.r + ROTATE_EDGE_OFFSET[zone.dataset.edge]);
      });
      const hud = box.querySelector(".angle-hud");
      if (hud) {
        const turning = gesture?.type === "rotate" && gesture.item === id;
        hud.hidden = !turning;
        if (turning) hud.textContent = `${Math.round(((item.r % 360) + 540) % 360 - 180)}°`;
      }
    });
  }

  function refreshControls() {
    control("undo").disabled = cursor === 0;
    control("redo").disabled = cursor === history.length - 1;
    control("delete").disabled = selected.size === 0;
    control("reset").hidden = history[cursor] === initial;
    const percent = `${Math.round(view.zoom * 100)}%`;
    const value = control("zoom-reset");
    value.textContent = percent;
    value.setAttribute("aria-label", `Zoom ${percent}. Reset zoom`);
  }

  function select(ids) {
    selected = new Set(ids.filter((id) => !state.get(id).del));
    items.forEach((el) => el.classList.toggle("is-selected", selected.has(el.dataset.item)));
    drawSelection();
    refreshControls();
  }

  function commit(message) {
    const next = snapshot();
    if (next === history[cursor]) return;
    history = history.slice(0, cursor + 1);
    history.push(next);
    // The original always stays first, so it can never be lost.
    if (history.length > HISTORY_LIMIT) history.splice(1, 1);
    cursor = history.length - 1;
    refreshControls();
    say(message);
  }

  function applySnapshot(snap) {
    finishEdit();
    for (const [id, item] of JSON.parse(snap)) state.set(id, item);
    top = Math.max(...[...state.values()].map((item) => item.z));
    state.forEach((_, id) => paint(id));
    select([...selected]);
  }

  function restore(index, message) {
    cursor = index;
    applySnapshot(history[cursor]);
    refreshControls();
    say(message);
  }

  const undo = () => { if (cursor > 0) restore(cursor - 1, "Undone"); };
  const redo = () => { if (cursor < history.length - 1) restore(cursor + 1, "Redone"); };

  function resetBoard() {
    applySnapshot(initial);
    top = items.length;
    select([]);
    setView(1, 0, 0);
    commit("Restored Original");
    sheet.focus({ preventScroll: true });
  }

  function removeSelected() {
    if (!selected.size) return;
    const names = [...selected].map(label);
    selected.forEach((id) => { state.get(id).del = true; paint(id); });
    select([]);
    const what = names.length > 2 ? `${names.length} items` : names.join(", ");
    commit(`Deleted ${what}. Undo is available.`);
    sheet.focus({ preventScroll: true });
  }

  function setView(zoom, x, y) {
    const rect = sheet.getBoundingClientRect();
    const scaledW = rect.width * zoom, scaledH = rect.height * zoom;
    view = { zoom, x: clamp(x, 80 - scaledW, rect.width - 80), y: clamp(y, 80 - scaledH, rect.height - 80) };
    stage.style.transform = zoom === 1 && !view.x && !view.y ? "" : `translate(${view.x}px, ${view.y}px) scale(${zoom})`;
    stage.style.setProperty("--zoom", String(zoom));
    refreshControls();
  }

  function zoomAt(factor, cx, cy) {
    const rect = sheet.getBoundingClientRect();
    const px = cx ?? rect.width / 2, py = cy ?? rect.height / 2;
    const zoom = clamp(view.zoom * factor, MIN_ZOOM, MAX_ZOOM), ratio = zoom / view.zoom;
    setView(zoom, px - (px - view.x) * ratio, py - (py - view.y) * ratio);
  }

  function fitBoard() {
    const live = items.filter((el) => !state.get(el.dataset.item).del);
    if (!live.length) { setView(1, 0, 0); return; }
    const rect = sheet.getBoundingClientRect();
    const bounds = live.map((el) => el.getBoundingClientRect());
    const toStage = (x, y) => ({ x: (x - rect.left - view.x) / view.zoom, y: (y - rect.top - view.y) / view.zoom });
    const low = toStage(Math.min(...bounds.map((b) => b.left)), Math.min(...bounds.map((b) => b.top)));
    const high = toStage(Math.max(...bounds.map((b) => b.right)), Math.max(...bounds.map((b) => b.bottom)));
    const pad = 32, footer = 64;
    const zoom = clamp(Math.min((rect.width - pad * 2) / (high.x - low.x), (rect.height - pad - footer) / (high.y - low.y)), MIN_ZOOM, 2);
    setView(zoom, (rect.width - (high.x - low.x) * zoom) / 2 - low.x * zoom, (rect.height - footer + pad - (high.y - low.y) * zoom) / 2 - low.y * zoom);
  }

  function toStagePoint(event) {
    const rect = sheet.getBoundingClientRect();
    return { x: (event.clientX - rect.left - view.x) / view.zoom, y: (event.clientY - rect.top - view.y) / view.zoom };
  }

  function raise(ids) {
    ids.forEach((id) => { state.get(id).z = ++top; paint(id); });
  }

  function startEdit(id) {
    const el = byId.get(id), text = textOf(el);
    if (!text || editing) return;
    select([id]);
    editing = { id, text, before: text.textContent };
    el.classList.add("is-editing");
    text.spellcheck = false;
    try { text.contentEditable = "plaintext-only"; } catch { text.contentEditable = "true"; }
    text.focus({ preventScroll: true });
    const range = document.createRange();
    range.selectNodeContents(text);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    say(`Editing ${label(id)}. Press Escape to cancel.`);
  }

  function finishEdit(cancel = false) {
    if (!editing) return;
    const { id, text, before } = editing;
    editing = null;
    const value = cancel ? before : text.textContent.trim();
    text.removeAttribute("contenteditable");
    byId.get(id).classList.remove("is-editing");
    getSelection()?.removeAllRanges();
    const item = state.get(id);
    if (value) item.text = value; else { item.text = before; item.del = true; selected.delete(id); }
    text.textContent = item.text;
    paint(id);
    select([...selected]);
    if (!cancel) commit(value ? `Edited ${label(id)}` : `Deleted ${label(id)}`);
  }

  function beginMove(event, point) {
    const ids = [...selected];
    gesture = { type: "move", id: event.pointerId, sx: event.clientX, sy: event.clientY, point, moved: false,
      base: new Map(ids.map((id) => [id, { x: state.get(id).x, y: state.get(id).y, place: layout(id) }])) };
  }

  sheet.addEventListener("pointerdown", (event) => {
    if (event.target.closest(".board-controls")) return;
    if (editing) {
      if (editing.text.contains(event.target)) return;
      finishEdit();
    }
    pressed = true;
    suppressClick = false;
    const point = toStagePoint(event);
    if (event.button === 1 || (event.button === 0 && spaceHeld)) {
      event.preventDefault();
      sheet.classList.add("is-panning");
      gesture = { type: "pan", id: event.pointerId, sx: event.clientX, sy: event.clientY, x: view.x, y: view.y };
      return;
    }
    if (event.button !== 0) return;

    const handle = event.target.closest("[data-handle]");
    if (handle) {
      event.preventDefault();
      const id = [...selected][0], item = state.get(id), place = layout(id);
      const name = handle.dataset.handle;
      gesture = { type: name === "rotate" ? "rotate" : "resize", id: event.pointerId, item: id, start: { ...item }, place,
        hx: name.includes("e") ? 1 : -1, hy: name.startsWith("s") ? 1 : -1,
        a0: Math.atan2(point.y - place.cy, point.x - place.cx) * 180 / Math.PI };
      return;
    }

    const target = event.target.closest("[data-item]");
    if (!target) {
      if (coarse.matches) { select([]); return; }
      event.preventDefault();
      sheet.focus({ preventScroll: true });
      const keep = event.shiftKey ? new Set(selected) : new Set();
      select([...keep]);
      gesture = { type: "marquee", id: event.pointerId, point, keep };
      return;
    }

    const id = target.dataset.item, wasSelected = selected.has(id), onLink = event.target.closest("a");
    if (coarse.matches && !wasSelected) { select([id]); return; }
    if (!onLink) event.preventDefault();
    if (event.shiftKey) select(wasSelected ? [...selected].filter((other) => other !== id) : [...selected, id]);
    else if (!wasSelected) select([id]);
    if (!onLink) target.focus({ preventScroll: true });
    if (!selected.has(id)) return;
    beginMove(event, point);
    gesture.clicked = id;
    gesture.wasSelected = wasSelected;
    gesture.shift = event.shiftKey;
  });

  addEventListener("pointermove", (event) => {
    if (!gesture || event.pointerId !== gesture.id) return;
    if (gesture.type === "pan") {
      setView(view.zoom, gesture.x + event.clientX - gesture.sx, gesture.y + event.clientY - gesture.sy);
      return;
    }
    const point = toStagePoint(event);
    if (gesture.type === "move") {
      if (!gesture.moved && Math.hypot(event.clientX - gesture.sx, event.clientY - gesture.sy) < 4) return;
      if (!gesture.moved) { gesture.moved = true; suppressClick = true; raise([...gesture.base.keys()]); }
      const dx = point.x - gesture.point.x, dy = point.y - gesture.point.y;
      gesture.base.forEach((base, id) => {
        const item = state.get(id), startX = base.place.cx - base.x, startY = base.place.cy - base.y;
        item.x = clamp(base.x + dx, -startX, stage.offsetWidth - startX);
        item.y = clamp(base.y + dy, -startY, stage.offsetHeight - startY);
        paint(id);
      });
    } else if (gesture.type === "resize") {
      const { start, place, hx, hy } = gesture, item = state.get(gesture.item);
      const angle = start.r * Math.PI / 180, cos = Math.cos(angle), sin = Math.sin(angle);
      const vx = -hx * place.w / 2, vy = -hy * place.h / 2;
      const anchorX = place.cx + (vx * cos - vy * sin) * start.s, anchorY = place.cy + (vx * sin + vy * cos) * start.s;
      const scale = clamp(Math.hypot(point.x - anchorX, point.y - anchorY) / Math.hypot(place.w, place.h), MIN_SCALE, MAX_SCALE);
      item.s = scale;
      item.x = start.x + anchorX - (vx * cos - vy * sin) * scale - place.cx;
      item.y = start.y + anchorY - (vx * sin + vy * cos) * scale - place.cy;
      paint(gesture.item);
    } else if (gesture.type === "rotate") {
      const { place } = gesture, item = state.get(gesture.item);
      let angle = gesture.start.r + Math.atan2(point.y - place.cy, point.x - place.cx) * 180 / Math.PI - gesture.a0;
      if (event.shiftKey) angle = Math.round(angle / 15) * 15;
      item.r = Math.round(angle * 10) / 10;
      paint(gesture.item);
    } else if (gesture.type === "marquee") {
      const x = Math.min(point.x, gesture.point.x), y = Math.min(point.y, gesture.point.y);
      const w = Math.abs(point.x - gesture.point.x), h = Math.abs(point.y - gesture.point.y);
      if (w + h < 4) return;
      marquee.hidden = false;
      marquee.style.width = `${w}px`;
      marquee.style.height = `${h}px`;
      marquee.style.transform = `translate(${x}px, ${y}px)`;
      const area = marquee.getBoundingClientRect();
      const hits = items.filter((el) => {
        if (state.get(el.dataset.item).del) return false;
        const box = el.getBoundingClientRect();
        return box.left < area.right && box.right > area.left && box.top < area.bottom && box.bottom > area.top;
      }).map((el) => el.dataset.item);
      select([...new Set([...gesture.keep, ...hits])]);
    }
    drawSelection();
  });

  function endGesture(event) {
    if (!gesture || event.pointerId !== gesture.id) return;
    const done = gesture;
    gesture = null;
    pressed = false;
    sheet.classList.remove("is-panning");
    marquee.hidden = true;
    if (done.type === "move") {
      if (done.moved) commit("Moved");
      else if (!done.shift && done.wasSelected) {
        if (selected.size > 1) select([done.clicked]);
        else if (coarse.matches && textOf(byId.get(done.clicked))) startEdit(done.clicked);
      }
    } else if (done.type === "resize") commit("Resized");
    else if (done.type === "rotate") { commit("Rotated"); drawSelection(); }
  }
  addEventListener("pointerup", endGesture);
  addEventListener("pointercancel", endGesture);

  sheet.addEventListener("click", (event) => {
    if (!suppressClick) return;
    suppressClick = false;
    event.preventDefault();
    event.stopPropagation();
  }, true);
  sheet.addEventListener("dragstart", (event) => event.preventDefault());
  sheet.addEventListener("dblclick", (event) => {
    const target = event.target.closest("[data-item]");
    if (target && textOf(target) && !editing) startEdit(target.dataset.item);
  });
  sheet.addEventListener("input", drawSelection);
  sheet.addEventListener("focusout", (event) => {
    if (editing && event.target === editing.text) finishEdit();
  });
  sheet.addEventListener("focusin", (event) => {
    const id = event.target.dataset?.item;
    if (!pressed && id && !selected.has(id)) select([id]);
  });
  sheet.addEventListener("wheel", (event) => {
    if (!event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    const rect = sheet.getBoundingClientRect();
    zoomAt(Math.exp(-clamp(event.deltaY, -30, 30) * 0.01), event.clientX - rect.left, event.clientY - rect.top);
  }, { passive: false });

  sheet.addEventListener("keydown", (event) => {
    if (editing) {
      if (event.key === "Escape") { event.preventDefault(); finishEdit(true); byId.get(selected.values().next().value)?.focus({ preventScroll: true }); }
      else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) { event.preventDefault(); const id = editing.id; finishEdit(); byId.get(id).focus({ preventScroll: true }); }
      return;
    }
    const command = event.metaKey || event.ctrlKey, key = event.key.toLowerCase();
    const onControl = event.target.closest("button, a");
    if (command && key === "z") { event.preventDefault(); if (event.shiftKey) redo(); else undo(); return; }
    if (command && key === "y") { event.preventDefault(); redo(); return; }
    if (command && key === "a") { event.preventDefault(); select(items.map((el) => el.dataset.item)); return; }
    if (command && (key === "=" || key === "+")) { event.preventDefault(); zoomAt(1.25); return; }
    if (command && key === "-") { event.preventDefault(); zoomAt(0.8); return; }
    if (command && key === "0") { event.preventDefault(); setView(1, 0, 0); return; }
    if (event.key === " " && !onControl) { event.preventDefault(); spaceHeld = true; sheet.classList.add("can-pan"); return; }
    if (onControl) return;
    if (event.key === "Delete" || event.key === "Backspace") { event.preventDefault(); removeSelected(); return; }
    if (event.key === "Escape") { select([]); return; }
    if (event.key === "Enter" && selected.size === 1) {
      const id = selected.values().next().value;
      if (textOf(byId.get(id))) { event.preventDefault(); startEdit(id); }
      return;
    }
    const move = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[event.key];
    if (move && selected.size) {
      event.preventDefault();
      const step = event.shiftKey ? 40 : 10;
      selected.forEach((id) => {
        const item = state.get(id);
        item.x += move[0] * step;
        item.y += move[1] * step;
        paint(id);
      });
      drawSelection();
      commit("Moved");
    }
  });
  const releaseSpace = () => { spaceHeld = false; sheet.classList.remove("can-pan"); };
  addEventListener("keyup", (event) => { if (event.key === " ") releaseSpace(); });
  addEventListener("blur", releaseSpace);

  const keepFocus = (run) => () => {
    run();
    if (document.activeElement?.disabled || document.activeElement === document.body) sheet.focus({ preventScroll: true });
  };
  control("undo").addEventListener("click", keepFocus(undo));
  control("redo").addEventListener("click", keepFocus(redo));
  control("delete").addEventListener("click", keepFocus(removeSelected));
  control("zoom-in").addEventListener("click", () => zoomAt(1.25));
  control("zoom-out").addEventListener("click", () => zoomAt(0.8));
  control("zoom-reset").addEventListener("click", () => setView(1, 0, 0));
  control("fit").addEventListener("click", fitBoard);
  control("reset").addEventListener("click", resetBoard);

  state.forEach((_, id) => paint(id));
  items.forEach((el) => {
    el.setAttribute("role", el.getAttribute("role") || "group");
    el.setAttribute("aria-label", el.dataset.label);
    el.setAttribute("aria-roledescription", "board item");
  });
  select(["headline"]);
  if ("ResizeObserver" in window) new ResizeObserver(drawSelection).observe(stage);

  const animated = stage.querySelector("[data-autoplay]");
  if (animated && "IntersectionObserver" in window) {
    new IntersectionObserver(([entry]) => animated.classList.toggle("is-offscreen", !entry.isIntersecting)).observe(animated);
  }
}

/* Two screens, one board: drag on either side and the other follows. Linh moves things too when you pause. */
function setupSync() {
  const demo = document.querySelector("[data-sync]");
  const mine = demo?.querySelector("[data-sync-source]");
  const theirs = demo?.querySelector("[data-sync-mirror]");
  if (!mine || !theirs) return;
  const line = demo.querySelector(".p2p-line");
  const cursorOnTheirs = theirs.querySelector(".peer");
  const cursorOnMine = mine.querySelector(".peer-linh");
  const items = [...mine.querySelectorAll("[data-mini]")];
  const twin = new Map();
  items.forEach((item) => {
    const copy = item.cloneNode(true);
    copy.removeAttribute("aria-label");
    theirs.insertBefore(copy, cursorOnTheirs);
    twin.set(item, copy);
    twin.set(copy, item);
  });
  const all = [...items, ...items.map((item) => twin.get(item))];
  const read = (item, name) => Number(item.style.getPropertyValue(name));
  const timers = new Map();
  let lastTouch = 0;
  function showCursor(cursor, node) {
    cursor.style.transform = `translate(${node.offsetLeft + node.offsetWidth * .6}px, ${node.offsetTop + node.offsetHeight * .6}px)`;
    cursor.classList.add("is-on");
    clearTimeout(timers.get(cursor));
    timers.set(cursor, setTimeout(() => cursor.classList.remove("is-on"), 1200));
  }
  function send(toRight) {
    line.classList.remove("send-right", "send-left");
    void line.offsetWidth;
    line.classList.add(toRight ? "send-right" : "send-left");
  }
  // `who`: "you" moves on your Mac, "linh" moves on her PC.
  function place(node, x, y, who) {
    const board = node.parentElement;
    const nx = Math.max(0, Math.min(1 - node.offsetWidth / board.clientWidth, x));
    const ny = Math.max(0, Math.min(1 - node.offsetHeight / board.clientHeight, y));
    for (const each of [node, twin.get(node)]) {
      each.style.setProperty("--x", nx.toFixed(4));
      each.style.setProperty("--y", ny.toFixed(4));
    }
    const onMine = mine.contains(node) ? node : twin.get(node);
    const onTheirs = twin.get(onMine);
    const fromMine = who === "you" && mine.contains(node);
    // The other screen shows a labelled cursor: yours on Linh's PC, hers on your Mac.
    if (fromMine) showCursor(cursorOnTheirs, onTheirs);
    else showCursor(cursorOnMine, onMine);
    send(fromMine);
  }
  all.forEach((node) => {
    const who = "you";
    node.tabIndex = mine.contains(node) ? 0 : -1;
    node.addEventListener("keydown", (event) => {
      const move = { ArrowLeft: [-.04, 0], ArrowRight: [.04, 0], ArrowUp: [0, -.04], ArrowDown: [0, .04] }[event.key];
      if (!move) return;
      event.preventDefault();
      lastTouch = performance.now();
      place(node, read(node, "--x") + move[0], read(node, "--y") + move[1], who);
    });
    node.addEventListener("pointerdown", (event) => {
      if (event.button !== 0) return;
      event.preventDefault();
      lastTouch = performance.now();
      node.setPointerCapture(event.pointerId);
      node.classList.add("is-lifted");
      const board = node.parentElement;
      const start = { px: event.clientX, py: event.clientY, x: read(node, "--x"), y: read(node, "--y") };
      const moved = (next) => {
        lastTouch = performance.now();
        place(node, start.x + (next.clientX - start.px) / board.clientWidth, start.y + (next.clientY - start.py) / board.clientHeight, who);
      };
      const done = () => {
        node.classList.remove("is-lifted");
        node.removeEventListener("pointermove", moved);
        node.removeEventListener("pointerup", done);
        node.removeEventListener("pointercancel", done);
      };
      node.addEventListener("pointermove", moved);
      node.addEventListener("pointerup", done);
      node.addEventListener("pointercancel", done);
    });
  });
  if (reducedMotion) return;
  // Linh's turn: every few seconds, while the demo is on screen and you are not dragging.
  let visible = false, busy = false;
  new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; }, { threshold: .4 }).observe(demo);
  setInterval(() => {
    if (!visible || busy || performance.now() - lastTouch < 4000) return;
    busy = true;
    const node = twin.get(items[Math.floor(Math.random() * items.length)]);
    const from = { x: read(node, "--x"), y: read(node, "--y") };
    const to = { x: .05 + Math.random() * .5, y: .05 + Math.random() * .55 };
    const began = performance.now();
    const step = (now) => {
      if (performance.now() - lastTouch < 300) { busy = false; return; }
      const t = Math.min(1, (now - began) / 1100);
      const e = t < .5 ? 2 * t * t : 1 - (-2 * t + 2) ** 2 / 2;
      place(node, from.x + (to.x - from.x) * e, from.y + (to.y - from.y) * e, "linh");
      if (t < 1) requestAnimationFrame(step); else busy = false;
    };
    requestAnimationFrame(step);
  }, 3200);
}

/* Tool stage: short demos behind one set of tabs. Each demo plays once when shown and then answers the pointer. */

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function onceVisible(element, run, threshold = .45) {
  if (!element) return;
  const watcher = new IntersectionObserver(([entry]) => {
    if (!entry.isIntersecting) return;
    watcher.disconnect();
    run();
  }, { threshold });
  watcher.observe(element);
}

function restartAnimations(root) {
  root.getAnimations?.({ subtree: true }).forEach((animation) => {
    if (animation instanceof CSSAnimation) { animation.cancel(); animation.play(); }
  });
}

let dragTop = 30;
function dragWithin(item, area, onMove) {
  item.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || event.target.closest("a, button, input")) return;
    event.preventDefault();
    item.setPointerCapture(event.pointerId);
    item.classList.add("is-lifted");
    item.style.zIndex = String(++dragTop);
    const box = area.getBoundingClientRect();
    const start = { x: event.clientX, y: event.clientY, left: item.offsetLeft, top: item.offsetTop };
    const move = (next) => {
      const left = Math.min(Math.max(start.left + next.clientX - start.x, -item.offsetWidth * .3), box.width - item.offsetWidth * .7);
      const top = Math.min(Math.max(start.top + next.clientY - start.y, -item.offsetHeight * .3), box.height - item.offsetHeight * .7);
      item.style.left = `${(left / box.width) * 100}%`;
      item.style.top = `${(top / box.height) * 100}%`;
      onMove?.();
    };
    const end = () => { item.classList.remove("is-lifted"); item.removeEventListener("pointermove", move); item.removeEventListener("pointerup", end); item.removeEventListener("pointercancel", end); };
    item.addEventListener("pointermove", move);
    item.addEventListener("pointerup", end);
    item.addEventListener("pointercancel", end);
  });
}

function setupDrop(stage) {
  const demo = stage.querySelector('[data-demo="drop"]');
  const board = demo.querySelector("[data-drop-board]");
  const cursor = demo.querySelector(".ghost-cursor");
  const sources = [...demo.querySelectorAll(".drop-src")];
  const spots = [[.02, .04], [.5, .1], [.16, .48], [.6, .56]];
  let run = 0;

  function makeCopy(source) {
    const copy = source.tagName === "IMG" ? source.cloneNode() : source.cloneNode(true);
    copy.classList.remove("drop-src", "is-used");
    copy.removeAttribute("data-src");
    return copy;
  }
  function place(source, x, y) {
    const item = document.createElement("div");
    item.className = "dropped";
    item.style.setProperty("--r", `${(Math.random() * 6 - 3).toFixed(1)}deg`);
    item.style.left = `${x * 100}%`;
    item.style.top = `${y * 100}%`;
    item.append(makeCopy(source));
    board.append(item);
    source.classList.add("is-used");
    dragWithin(item, board);
    return item;
  }
  function reset() {
    board.replaceChildren();
    sources.forEach((source) => source.classList.remove("is-used"));
  }
  function pointIn(element, fx = .5, fy = .5) {
    const s = stage.getBoundingClientRect();
    const r = element.getBoundingClientRect();
    return { x: r.left - s.left + r.width * fx, y: r.top - s.top + r.height * fy };
  }
  async function play() {
    const mine = ++run;
    reset();
    if (reducedMotion) { sources.forEach((source, index) => place(source, ...spots[index])); return; }
    await wait(250);
    for (let index = 0; index < sources.length; index += 1) {
      if (mine !== run || demo.hidden) return;
      const source = sources[index];
      const from = pointIn(source);
      const b = board.getBoundingClientRect();
      const s = stage.getBoundingClientRect();
      const to = { x: b.left - s.left + b.width * (spots[index][0] + .18), y: b.top - s.top + b.height * (spots[index][1] + .12) };
      const proxy = makeCopy(source);
      proxy.classList.add("drag-proxy");
      Object.assign(proxy.style, { position: "absolute", left: "0", top: "0", width: `${source.offsetWidth * 1.15}px` });
      demo.append(proxy);
      const path = [{ transform: `translate(${from.x}px, ${from.y}px)` }, { transform: `translate(${to.x}px, ${to.y}px)` }];
      const timing = { duration: 720, easing: "cubic-bezier(.45, 0, .2, 1)", fill: "forwards" };
      cursor.style.opacity = "1";
      proxy.animate(path.map((frame) => ({ transform: `${frame.transform} translate(-50%, -50%) rotate(-3deg)` })), timing);
      await cursor.animate(path, timing).finished;
      proxy.remove();
      if (mine !== run) return;
      place(source, ...spots[index]);
      await wait(160);
    }
    cursor.style.opacity = "0";
  }
  // Let people drag the thumbnails in themselves.
  sources.forEach((source) => {
    source.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || source.classList.contains("is-used")) return;
      event.preventDefault();
      run += 1;
      cursor.style.opacity = "0";
      source.setPointerCapture(event.pointerId);
      const proxy = makeCopy(source);
      proxy.classList.add("drag-proxy");
      document.body.append(proxy);
      const follow = (next) => { proxy.style.left = `${next.clientX - 70}px`; proxy.style.top = `${next.clientY - 44}px`; };
      follow(event);
      const end = (last) => {
        source.removeEventListener("pointermove", follow);
        source.removeEventListener("pointerup", end);
        source.removeEventListener("pointercancel", end);
        proxy.remove();
        const b = board.getBoundingClientRect();
        if (last.type === "pointerup" && last.clientX > b.left && last.clientX < b.right && last.clientY > b.top && last.clientY < b.bottom) {
          place(source, (last.clientX - b.left) / b.width - .18, (last.clientY - b.top) / b.height - .12);
        }
      };
      source.addEventListener("pointermove", follow);
      source.addEventListener("pointerup", end);
      source.addEventListener("pointercancel", end);
    });
  });
  demo.querySelector("[data-drop-replay]").addEventListener("click", play);
  return { enter: play };
}

// Overlay in three steps: the board window goes away and leaves the references (1), they fade (2),
// then the pen passes under them (3). Each button can also be pressed by hand.
function setupOverlay(stage) {
  const demo = stage.querySelector('[data-demo="overlay"]');
  const range = demo.querySelector("[data-overlay-opacity]");
  const output = demo.querySelector("[data-overlay-value]");
  const overlayButton = demo.querySelector('[data-ov="overlay"]');
  const throughButton = demo.querySelector('[data-ov="through"]');
  let timers = [];
  const apply = () => {
    demo.style.setProperty("--o", String(range.value / 100));
    output.textContent = `${range.value}%`;
  };
  const set = (overlay, through) => {
    demo.classList.toggle("is-overlay", overlay);
    demo.classList.toggle("is-through", overlay && through);
    overlayButton.setAttribute("aria-pressed", String(overlay));
    throughButton.setAttribute("aria-pressed", String(overlay && through));
    throughButton.disabled = !overlay;
    range.disabled = !overlay;
    if (overlay && through) restartAnimations(demo);
  };
  const stop = () => { timers.forEach(clearTimeout); timers = []; };
  range.addEventListener("input", () => { stop(); apply(); });
  overlayButton.addEventListener("click", () => { stop(); set(!demo.classList.contains("is-overlay"), false); });
  throughButton.addEventListener("click", () => { stop(); set(true, !demo.classList.contains("is-through")); });
  apply();
  set(false, false);
  return {
    enter() {
      stop();
      if (reducedMotion) { set(true, true); return; }
      set(false, false);
      range.value = "100"; apply();
      timers = [
        setTimeout(() => set(true, false), 1100),
        setTimeout(() => { range.value = "60"; apply(); }, 2100),
        setTimeout(() => set(true, true), 3000),
      ];
    },
  };
}

// Markup: arrow, ring, highlighter and bubble drawn one after another.
function setupMarkup(stage) {
  const demo = stage.querySelector('[data-demo="markup"]');
  const play = () => {
    demo.classList.remove("is-drawn");
    void demo.offsetWidth;
    demo.classList.add("is-drawn");
  };
  demo.querySelector("[data-markup-replay]").addEventListener("click", play);
  if (reducedMotion) demo.classList.add("is-drawn");
  return { enter: play };
}

function setupValues(stage) {
  const demo = stage.querySelector('[data-demo="values"]');
  const wipe = demo.querySelector("[data-wipe]");
  const handle = demo.querySelector("[data-wipe-handle]");
  const picker = demo.querySelector("[data-picker]");
  const hexLabel = demo.querySelector("[data-picker-hex]");
  const valueLabel = demo.querySelector("[data-picker-value]");
  const dot = demo.querySelector("[data-pick-dot]");
  const image = wipe.querySelector("img");
  // Where the picker reads when nothing is pointed at yet: the glow beside the sun, on the grayscale side.
  const HOME = [.72, .3];
  let cut = 50;
  let pixels;
  let point = HOME;
  // Value as painters use it: CIE L* (0 = black, 100 = white) from sRGB.
  const lightness = (r, g, b) => {
    const lin = (c) => { c /= 255; return c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4; };
    const y = .2126 * lin(r) + .7152 * lin(g) + .0722 * lin(b);
    return Math.round(y > 216 / 24389 ? 116 * Math.cbrt(y) - 16 : y * 24389 / 27);
  };
  // sRGB gray level whose L* is `value`.
  const grayOf = (value) => {
    const y = value > 8 ? ((value + 16) / 116) ** 3 : value * 27 / 24389;
    const c = y <= .0031308 ? 12.92 * y : 1.055 * y ** (1 / 2.4) - .055;
    return Math.round(Math.min(1, Math.max(0, c)) * 255);
  };
  const setCut = (value) => {
    cut = Math.min(100, Math.max(0, value));
    wipe.style.setProperty("--cut", `${cut}%`);
    handle.setAttribute("aria-valuenow", String(Math.round(cut)));
    // The picked point may cross the wipe: re-read it so colour vs grayscale stays true.
    if (pixels && (point[0] * 100 >= cut) !== (point[0] * 100 >= previousCut)) read(...point);
    previousCut = cut;
  };
  let previousCut = cut;
  function sample(event) {
    const r = wipe.getBoundingClientRect();
    read((event.clientX - r.left) / r.width, (event.clientY - r.top) / r.height);
  }
  function read(fx, fy) {
    if (fx < 0 || fx > 1 || fy < 0 || fy > 1) return;
    point = [fx, fy];
    dot.style.setProperty("--px", `${fx * 100}%`);
    dot.style.setProperty("--py", `${fy * 100}%`);
    try {
      if (!pixels) {
        const canvas = document.createElement("canvas");
        canvas.width = 300; canvas.height = 190;
        const context = canvas.getContext("2d", { willReadFrequently: true });
        context.drawImage(image, 0, 0, canvas.width, canvas.height);
        pixels = { context, w: canvas.width, h: canvas.height };
      }
      let [red, green, blue] = pixels.context.getImageData(Math.floor(fx * (pixels.w - 1)), Math.floor(fy * (pixels.h - 1)), 1, 1).data;
      // A point's value is the same on both sides of the wipe; the grayscale side shows the gray of that value.
      const value = lightness(red, green, blue);
      if (fx * 100 >= cut) red = green = blue = grayOf(value);
      const hex = `#${[red, green, blue].map((v) => v.toString(16).padStart(2, "0")).join("").toUpperCase()}`;
      picker.style.setProperty("--pick", hex);
      hexLabel.textContent = hex;
      valueLabel.textContent = `Value ${value}`;
    } catch { /* Some browsers refuse to read SVG pixels; the swatch keeps its last colour. */ }
  }
  wipe.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    wipe.setPointerCapture(event.pointerId);
    const move = (next) => { const r = wipe.getBoundingClientRect(); setCut(((next.clientX - r.left) / r.width) * 100); sample(next); };
    move(event);
    const end = () => { wipe.removeEventListener("pointermove", move); wipe.removeEventListener("pointerup", end); };
    wipe.addEventListener("pointermove", move);
    wipe.addEventListener("pointerup", end);
  });
  wipe.addEventListener("pointermove", (event) => { if (!event.buttons) sample(event); });
  handle.addEventListener("keydown", (event) => {
    const step = { ArrowLeft: -5, ArrowRight: 5, Home: -100, End: 100 }[event.key];
    if (step) { event.preventDefault(); setCut(cut + step); }
  });
  const home = () => { pixels = undefined; read(...HOME); };
  if (image.complete && image.naturalWidth) home(); else image.addEventListener("load", home, { once: true });
  async function enter() {
    if (reducedMotion) return;
    const start = performance.now();
    const sweep = (now) => {
      const t = Math.min(1, (now - start) / 1400);
      setCut(50 + Math.sin(t * Math.PI * 2) * 30 * (1 - t));
      if (t < 1 && !demo.hidden) requestAnimationFrame(sweep);
    };
    requestAnimationFrame(sweep);
  }
  return { enter };
}

function setupColour(stage) {
  const demo = stage.querySelector('[data-demo="colour"]');
  const grid = demo.querySelector("[data-tiles]");
  const button = demo.querySelector("[data-sort]");
  const colours = [
    [196, 62, 38], [12, 78, 62], [48, 92, 58], [220, 60, 52], [282, 42, 48], [168, 54, 40], [24, 84, 56], [340, 70, 60],
    [96, 40, 46], [204, 70, 30], [0, 0, 82], [36, 70, 72], [150, 46, 56], [260, 48, 62], [188, 74, 46], [6, 72, 44],
    [52, 86, 66], [320, 46, 42], [120, 30, 34], [214, 40, 70], [0, 0, 24], [28, 50, 40], [176, 60, 62], [300, 30, 70],
  ];
  const tiles = colours.map(([h, s, l]) => {
    const tile = document.createElement("span");
    tile.className = "tile";
    tile.style.background = `hsl(${h} ${s}% ${l}%)`;
    tile.dataset.key = String(s < 8 ? 1000 + (100 - l) : h * 2 + (100 - l) / 100);
    return tile;
  });
  let sorted = false;
  function arrange(order, animate) {
    const before = new Map(tiles.map((tile) => [tile, tile.getBoundingClientRect()]));
    grid.replaceChildren(...order);
    if (!animate || reducedMotion) return;
    order.forEach((tile, index) => {
      const old = before.get(tile);
      const now = tile.getBoundingClientRect();
      if (!old?.width) return;
      tile.animate([
        { transform: `translate(${old.left - now.left}px, ${old.top - now.top}px)` },
        { transform: "translate(0, 0)" },
      ], { duration: 620, delay: index * 14, easing: "cubic-bezier(.34, 1.3, .64, 1)", fill: "backwards" });
    });
  }
  const shuffled = () => [...tiles].sort(() => Math.random() - .5);
  button.addEventListener("click", () => {
    sorted = !sorted;
    arrange(sorted ? [...tiles].sort((a, b) => a.dataset.key - b.dataset.key) : shuffled(), true);
    button.textContent = sorted ? "Shuffle" : "Sort by colour";
  });
  arrange(shuffled(), false);
  return {
    enter() {
      sorted = false;
      button.textContent = "Sort by colour";
      arrange(shuffled(), false);
      if (!reducedMotion) wait(700).then(() => { if (!demo.hidden && !sorted) button.click(); });
    },
  };
}

function setupVersions(stage) {
  const demo = stage.querySelector('[data-demo="versions"]');
  const board = demo.querySelector("[data-versions-board]");
  const items = Object.fromEntries([...board.querySelectorAll("[data-v]")].map((item) => [item.dataset.v, item]));
  const buttons = [...demo.querySelectorAll("[data-version]")];
  // Each version: item -> [x, y, rotation, visible] as fractions of the board.
  const versions = [
    { a: [.34, .28, 0, 1], b: [.34, .28, 0, 0], c: [.4, .4, 0, 0], d: [.4, .4, 0, 0] },
    { a: [.06, .12, -2, 1], b: [.5, .2, 2, 1], c: [.4, .4, 0, 0], d: [.4, .4, 0, 0] },
    { a: [.06, .12, -2, 1], b: [.5, .2, 2, 1], c: [.38, .58, 3, 1], d: [.7, .08, 0, 0] },
    { a: [.1, .32, -3, 1], b: [.56, .1, 1, 1], c: [.44, .6, -2, 1], d: [.12, .1, 0, 1] },
  ];
  let current = 3;
  let timers = [];
  function show(index) {
    current = index;
    const width = board.clientWidth;
    const height = board.clientHeight;
    Object.entries(versions[index]).forEach(([key, [x, y, r, on]]) => {
      const item = items[key];
      item.style.transform = `translate(${x * width}px, ${y * height}px) rotate(${r}deg) scale(${on ? 1 : .6})`;
      item.style.opacity = on ? "1" : "0";
    });
    buttons.forEach((button, i) => button.setAttribute("aria-current", String(i === index)));
  }
  buttons.forEach((button, index) => button.addEventListener("click", () => { timers.forEach(clearTimeout); show(index); }));
  addEventListener("resize", () => show(current));
  return {
    enter() {
      timers.forEach(clearTimeout);
      show(reducedMotion ? 3 : 0);
      if (!reducedMotion) timers = [1, 2, 3].map((step) => setTimeout(() => show(step), step * 850));
    },
  };
}

function setupTools() {
  const setups = { drop: setupDrop, markup: setupMarkup, overlay: setupOverlay, values: setupValues, colour: setupColour, versions: setupVersions };
  document.querySelectorAll("[data-stage-for]").forEach((stage) => {
    const setup = setups[stage.dataset.stageFor];
    if (!setup) return;
    const demo = setup(stage);
    // Each demo plays once when it scrolls into view; its own button replays it.
    onceVisible(stage, () => demo.enter());
  });
}

/* Stats panel on the hero board: real frame rate and item count, like the app's own panel. */
function setupStats() {
  const panel = document.querySelector('[data-item="stats"]');
  const board = document.querySelector("[data-board]");
  if (!panel || !board) return;
  const fps = panel.querySelector('[data-stat="fps"]');
  const count = panel.querySelector('[data-stat="items"]');
  const graph = panel.querySelector("[data-stat-graph]");
  const samples = [];
  let visible = true, frames = 0, since = performance.now();
  new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; }).observe(board);
  const tick = (now) => {
    frames += 1;
    if (now - since >= 500) {
      const rate = Math.round((frames * 1000) / (now - since));
      frames = 0; since = now;
      if (visible) {
        fps.textContent = String(rate);
        count.textContent = String(board.querySelectorAll("[data-item]:not(.is-deleted)").length);
        samples.push(Math.min(rate, 120));
        if (samples.length > 24) samples.shift();
        graph.setAttribute("points", samples.map((v, i) => `${(i / 23) * 120},${22 - (v / 120) * 20}`).join(" "));
      }
    }
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

/* The closing board: everything on it can be picked up and moved. */
function setupEndBoard() {
  const board = document.querySelector("[data-end-board]");
  board?.querySelectorAll("[data-end]").forEach((item) => dragWithin(item, board));
}

setupBoard();
setupTools();
setupSync();
setupStats();
setupEndBoard();
