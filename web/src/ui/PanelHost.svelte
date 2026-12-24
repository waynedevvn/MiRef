<script lang="ts">
  import { flushSync, onMount } from 'svelte';
  import type { App, ShellEffect } from '../api';
  import { playerBarPosition } from '../canvas/player';
  import type { InputController } from '../input';
  import { isPopoverWidget, type UiNode, type UiValue } from './types';
  import {
    parsePanelAnchors,
    setUiContext,
    stopCanvasEvent,
    warnUnknownOnce,
    type PanelAnchors,
  } from './context';
  import NodeRenderer from './NodeRenderer.svelte';
  import Icon from './widgets/Icon.svelte';
  import { focusUiNode } from './widgets/focus';
  import { computePopoverPlacement } from './popoverPosition';
  import { placeSubmenu } from './submenuPosition';
  import { topPhoneOverlay, type PhoneOverlay } from './phoneOverlay';
  import { layerDrag } from './layerDrag';
  import {
    PANEL_MARGIN,
    TOPBAR_CLEARANCE,
    placeSelectionBar,
    type SelectionBarPin,
  } from './selectionBarPosition';

  const PHONE_MAX_WIDTH = 600;
  /** A phone on its side: lower than this and narrower than `PHONE_LANDSCAPE_MAX_WIDTH` (miref-web `compact_layout`). */
  const PHONE_LANDSCAPE_MAX_HEIGHT = 500;
  const PHONE_LANDSCAPE_MAX_WIDTH = 1024;
  /** The grouped dock slots open the same Preview-style icon palette (Select, Shapes, Draw, Sticker). */
  const DOCK_PALETTE_POPOVERS =
    '[data-node-id="dock:select"], [data-node-id="dock:shapes"], [data-node-id="dock:draw"], [data-node-id="dock:sticker"]';
  /** Popovers that open as a full-width sheet above the phone tool bar (the rest stay small menus). */
  const PHONE_SHEET_POPOVERS = `.miref-phone-bar .miref-selection-bar .miref-popover, ${DOCK_PALETTE_POPOVERS}, [data-node-id="dock:more"], [data-node-id="pages:sheet"]`;
  /** Popovers centred on their trigger instead of left-aligned (the dock palettes). */
  const CENTERED_POPOVERS = DOCK_PALETTE_POPOVERS;
  const DOCK_SHARED_ROW_MIN_W = 1180;
  const EDGE_TRIGGER = 14;
  const EDGE_LEAVE_MS = 180;
  const TOP_CHROME_ZONE = 88;
  const BOTTOM_CHROME_ZONE = 88;
  const BOTTOM_STACKED_ZONE = 140;
  const LEFT_PANEL_ZONE = 306;
  const RIGHT_PANEL_ZONE = 328;
  const MENU_MARGIN = 8;
  const POPOVER_MARGIN = 8;
  const POPOVER_GAP = 6;
  /** Height of the one-row phone top bar plus its gap: phone sheets stop below it. */
  const PHONE_TOPBAR_CLEARANCE = 56;
  /** Widest phone sheet (a phone on its side); upright phones are narrower, so their sheets are full width. */
  const PHONE_SHEET_MAX_WIDTH = 480;

  type UiInputBridge = Pick<InputController, 'ui' | 'uiKey'>;

  let {
    app,
    input,
    anchors,
    onEffects,
    touch,
    iconBase = './icons/',
    revision = 0,
    textEditing = false,
    chromePinned,
  }: {
    app: App;
    /** Input controller (E12): routes `ui` and `uiKey` through its synchronous `afterInput` effect dispatcher. */
    input?: UiInputBridge;
    /** Floating-panel anchor coordinates from `ref_scene::Overlay` (`selectionBox`, `topLabelLift`, `contextMenuAt`). */
    anchors?: PanelAnchors | null;
    /** Synchronous effect handler when `PanelHost` runs without an `InputController`; receives all drained effects. */
    onEffects?: (effects: ShellEffect[]) => void;
    touch?: boolean;
    iconBase?: string;
    revision?: number;
    /** Whether a board item's text is currently being edited in the text sink (hides phone chrome). */
    textEditing?: boolean;
    /** Optional override for whether UI chrome stays pinned visible (tests/harnesses). */
    chromePinned?: boolean;
  } = $props();

  let rootEl = $state<HTMLDivElement | null>(null);
  let safeProbeEl = $state<HTMLDivElement | null>(null);
  let selectionEl = $state<HTMLDivElement | null>(null);
  let contextMenuEl = $state<HTMLDivElement | null>(null);
  let contextSubmenuEl = $state<HTMLDivElement | null>(null);
  let contextSubmenu2El = $state<HTMLDivElement | null>(null);
  let mainMenuBarEl = $state<HTMLDivElement | null>(null);
  let mainDropdownEl = $state<HTMLDivElement | null>(null);
  let mainSubmenuEl = $state<HTMLDivElement | null>(null);

  let viewportWidth = $state(typeof window !== 'undefined' ? window.innerWidth : 1280);
  let viewportHeight = $state(typeof window !== 'undefined' ? window.innerHeight : 800);
  let playerWidth = $state(0);
  let playerHeight = $state(0);
  // Layout viewport (the canvas size miref-web sees); unlike the visual viewport it does not shrink for the keyboard.
  let layoutWidth = $state(typeof window !== 'undefined' ? window.innerWidth : 1280);
  let layoutHeight = $state(typeof window !== 'undefined' ? window.innerHeight : 800);
  let vvOffsetTop = $state(0);
  let vvOffsetLeft = $state(0);
  let hasVisualViewport = $state(false);
  let safeInsets = $state({ top: 0, right: 0, bottom: 0, left: 0 });

  let coarsePointer = $state(
    typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(pointer: coarse)').matches
      : false,
  );
  let anyHover = $state(
    typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? (() => {
          const mq = window.matchMedia('(any-hover: hover)');
          return mq.media === 'not all' ? true : mq.matches;
        })()
      : true,
  );
  let localRev = $state(0);
  let hintedNames: string[] | null = null;
  const cachedRaw = new Map<string, string>();
  const cachedNodes = new Map<string, UiNode>();

  let inputOverride = $state<UiInputBridge | null | undefined>(undefined);
  let anchorsOverride = $state<PanelAnchors | null | undefined>(undefined);
  let textEditingOverride = $state<boolean | undefined>(undefined);
  let chromePinnedOverride = $state<boolean | undefined>(undefined);

  let selectionSize = $state<[number, number]>([420, 40]);
  let contextMenuSize = $state<[number, number]>([242, 260]);
  let contextSubmenuSize = $state<[number, number]>([220, 220]);
  let contextSubmenu2Size = $state<[number, number]>([220, 220]);
  let contextSubAnchorOffset = $state<number | null>(null);
  let contextSub2AnchorOffset = $state<number | null>(null);
  let contextSubFirstItemOffset = $state(6);
  let contextSub2FirstItemOffset = $state(6);
  let mainDropdownSize = $state<[number, number]>([264, 300]);
  let mainSubmenuSize = $state<[number, number]>([226, 220]);
  let mainSubAnchorTop = $state<number | null>(null);
  let mainSubFirstItemOffset = $state(6);
  let mainMenuBarRect = $state<{ top: number; bottom: number; left: number; activeLeft: number | null }>({
    top: 56,
    bottom: 94,
    left: 14,
    activeLeft: null,
  });

  type EdgeName = 'top' | 'bottom' | 'left' | 'right';
  let edgeTop = $state(false);
  let edgeBottom = $state(false);
  let edgeLeft = $state(false);
  let edgeRight = $state(false);
  let leftPanelHold = $state(false);
  let rightPanelHold = $state(false);
  let edgeHideGen = 0;
  let edgeHideTimer: number | null = null;
  let edgeWant: [boolean, boolean, boolean, boolean] = [false, false, false, false];
  let focusEdge = $state<EdgeName | null>(null);
  let listEdge = $state<EdgeName | null>(null);
  // A click leaves focus on its control (Chromium focuses buttons); that must not hold chrome open, or closing a
  // select/popover with Escape keeps a mouse-opened edge revealed. Keyboard and `focusUi` focus still hold it, and
  // so does a clicked text field or slider, which the user keeps using after the pointer leaves the edge.
  let focusViaPointer = false;

  const isTouch = $derived(touch ?? coarsePointer);
  const hoverCapable = $derived(!isTouch || anyHover);
  // Same rule as miref-web `compact_layout`, which switches the core to its compact phone panels.
  const isPhone = $derived(
    layoutWidth < PHONE_MAX_WIDTH ||
      (layoutHeight < PHONE_LANDSCAPE_MAX_HEIGHT && layoutWidth < PHONE_LANDSCAPE_MAX_WIDTH),
  );
  const isPhoneLandscape = $derived(isPhone && layoutWidth > layoutHeight && layoutWidth >= PHONE_MAX_WIDTH);
  const isTextEditing = $derived(textEditingOverride !== undefined ? textEditingOverride : textEditing);
  const hidePhoneChrome = $derived(isPhone && isTextEditing);
  const activeInput = $derived(inputOverride !== undefined ? inputOverride : (input ?? null));

  export function refresh(names?: string[]): void {
    hintedNames = names ?? null;
    localRev += 1;
  }

  export function setInput(controller: UiInputBridge | null): void {
    inputOverride = controller;
  }

  export function setAnchors(next: PanelAnchors | null): void {
    anchorsOverride = next;
  }

  export function setTextEditing(editing: boolean): void {
    textEditingOverride = editing;
  }

  export function setChromePinned(pinned: boolean | undefined): void {
    chromePinnedOverride = pinned;
  }

  function slotEdgeFor(el: Element | null): EdgeName | null {
    if (!el) return null;
    if (el.closest('.miref-slot-topbar-left, .miref-slot-topbar-right, .miref-slot-topbar-following')) return 'top';
    if (el.closest('.miref-slot-layers')) return 'left';
    if (el.closest('.miref-slot-properties')) return 'right';
    if (el.closest('.miref-slot-dock, .miref-slot-pages, .miref-slot-bottom-right')) return 'bottom';
    return null;
  }

  function edgeForFocusId(id: string): EdgeName | null {
    if (id.startsWith('topbar:')) return 'top';
    if (id.startsWith('layers:')) return 'left';
    if (id.startsWith('properties:') || id.startsWith('comments:')) return 'right';
    if (
      id.startsWith('dock:') ||
      id.startsWith('pages:') ||
      id.startsWith('camera:') ||
      id.startsWith('player:') ||
      id.startsWith('minimap:')
    ) {
      return 'bottom';
    }
    return null;
  }

  /** Apply a `focusUi` effect (`id` or `null` to return focus to the canvas), flushing pending panel DOM first. */
  export function focusUi(id: string | null): boolean {
    if (!rootEl) return false;
    if (id !== null) {
      const targetEdge = edgeForFocusId(id);
      // `focusUi` is an app-driven reveal, not a click: its focus holds the owning edge like keyboard focus does.
      focusViaPointer = false;
      flushSync(() => {
        if (targetEdge) focusEdge = targetEdge;
        localRev += 1;
      });
    }
    const ok = focusUiNode(rootEl, id);
    if (!ok || id === null) {
      const active = rootEl.ownerDocument.activeElement;
      focusEdge = active instanceof Element && rootEl.contains(active) ? slotEdgeFor(active) : null;
    }
    return ok;
  }

  /** Run `focusUi` effects inside a drained batch against the mounted panel tree. */
  export function applyEffects(effects: ShellEffect[]): void {
    for (const effect of effects) {
      if (effect.kind === 'focusUi') {
        focusUi(effect.id);
      }
    }
  }

  function dispatchLocalEffects(bumpWhenEmpty: boolean): void {
    if (!onEffects) {
      if (bumpWhenEmpty) localRev += 1;
      return;
    }
    const drained = app.takeEffects();
    if (drained.length === 0) {
      if (bumpWhenEmpty) localRev += 1;
      return;
    }
    if (drained.some((e) => e.kind === 'focusUi')) {
      flushSync(() => {
        localRev += 1;
      });
      applyEffects(drained);
    } else {
      localRev += 1;
    }
    onEffects(drained);
  }

  /** Where the user dragged each floating bar to (viewport px, top-left). Absent = the default place. */
  let barPlaces = $state<{ selection?: [number, number]; toolOptions?: [number, number] }>({});
  let barKindNow: 'selection' | 'toolOptions' = 'toolOptions';

  /** The grip's events also update the place this host draws the bar at (the core keeps its own copy). */
  function trackBarPlace(value: UiValue): void {
    if (value && typeof value === 'object' && !Array.isArray(value) && value.type === 'doubleClick') {
      barPlaces = { ...barPlaces, [barKindNow]: undefined };
    } else if (Array.isArray(value) && value.every(Number.isFinite)) {
      barPlaces = { ...barPlaces, [barKindNow]: [value[0], value[1]] };
    }
  }

  /** Keep a dragged point inside the window so an overshooting pointer never stores an off-screen place. */
  function clampBarPoint(value: UiValue): UiValue {
    if (!Array.isArray(value) || !value.every(Number.isFinite)) return value;
    const [barW, barH] = selectionSize;
    const minLeft = safeInsets.left + POPOVER_MARGIN;
    const minTop = safeInsets.top + POPOVER_MARGIN;
    return [
      clamp(value[0], minLeft, Math.max(minLeft, viewportWidth - safeInsets.right - POPOVER_MARGIN - barW)),
      clamp(value[1], minTop, Math.max(minTop, viewportHeight - safeInsets.bottom - POPOVER_MARGIN - barH)),
    ];
  }

  function emitUi(panel: string, id: string, value: UiValue): void {
    if (panel === 'selection' && id === 'sel:bar-grip') {
      value = clampBarPoint(value);
      trackBarPlace(value);
    }
    const controller = activeInput;
    if (controller) {
      controller.ui(panel, id, value);
      localRev += 1;
      return;
    }
    app.ui(panel, id, value);
    dispatchLocalEffects(true);
  }

  function emitUiKey(
    panel: string,
    id: string,
    key: string,
    code: string,
    mods: number,
    text: string,
  ): boolean {
    const controller = activeInput;
    if (controller) {
      const handled = controller.uiKey(panel, id, key, code, mods, text);
      if (handled) localRev += 1;
      return handled;
    }
    const handled = app.uiKey?.(panel, id, key, code, mods, text) ?? false;
    dispatchLocalEffects(handled);
    return handled;
  }

  setUiContext({
    emit: emitUi,
    uiKey: emitUiKey,
    isTouch: () => isTouch,
    iconBase: () => iconBase,
    warnUnknown: warnUnknownOnce,
    label: (key) => labels()[key],
    resumeTextEdit: () => {
      if (isTextEditing) {
        rootEl?.ownerDocument.querySelector<HTMLElement>('[data-miref-text-sink]')?.focus({ preventScroll: true });
      }
    },
  });

  let labelCache: Partial<Record<string, string>> | null = null;
  function labels(): Partial<Record<string, string>> {
    labelCache ??= app.labels?.() ?? {};
    return labelCache;
  }

  function clamp(value: number, min: number, max: number): number {
    return Math.min(Math.max(value, min), Math.max(min, max));
  }

  function measureSafeInsets(): void {
    if (!safeProbeEl || typeof getComputedStyle !== 'function') return;
    const cs = getComputedStyle(safeProbeEl);
    const top = parseFloat(cs.top) || 0;
    const right = parseFloat(cs.right) || 0;
    const bottom = parseFloat(cs.bottom) || 0;
    const left = parseFloat(cs.left) || 0;
    if (
      top !== safeInsets.top ||
      right !== safeInsets.right ||
      bottom !== safeInsets.bottom ||
      left !== safeInsets.left
    ) {
      safeInsets = { top, right, bottom, left };
    }
  }

  function repositionPopovers(): void {
    if (!rootEl || typeof window === 'undefined') return;
    const surfaces = rootEl.querySelectorAll<HTMLElement>('.miref-popover-surface, .miref-select-list');
    if (surfaces.length === 0) return;
    measureSafeInsets();
    const minLeft = vvOffsetLeft + safeInsets.left + POPOVER_MARGIN;
    const maxRight = vvOffsetLeft + viewportWidth - safeInsets.right - POPOVER_MARGIN;
    const minTop = vvOffsetTop + safeInsets.top + POPOVER_MARGIN;
    const maxBottom = vvOffsetTop + viewportHeight - safeInsets.bottom - POPOVER_MARGIN;
    const availW = Math.max(80, maxRight - minLeft);
    const availH = Math.max(40, maxBottom - minTop);

    const phoneBottom = isPhone ? rootEl.querySelector<HTMLElement>('.miref-bottom-phone') : null;
    for (const surface of surfaces) {
      const anchor = surface.closest<HTMLElement>('.miref-popover, .miref-select, .miref-stepper');
      if (!anchor) continue;
      const anchorRect = anchor.getBoundingClientRect();
      if (phoneBottom && anchor.matches(PHONE_SHEET_POPOVERS)) {
        placePhoneSheet(surface, phoneBottom, anchorRect, minLeft, availW, minTop);
        continue;
      }
      surface.classList.remove('is-phone-sheet');
      const scrollTop = surface.scrollTop;

      surface.style.position = 'fixed';
      surface.style.left = '0px';
      surface.style.top = '0px';
      surface.style.right = 'auto';
      surface.style.bottom = 'auto';
      surface.style.maxWidth = `${Math.floor(availW)}px`;
      surface.style.maxHeight = `${Math.floor(availH)}px`;
      surface.style.overflowY = 'auto';
      surface.style.zIndex = '60';

      // Compensate if an ancestor filter/transform establishes a containing block for fixed positioning.
      const zeroRect = surface.getBoundingClientRect();
      const cbLeft = zeroRect.left;
      const cbTop = zeroRect.top;

      const popW = Math.min(zeroRect.width || surface.offsetWidth || 200, availW);
      const popH = Math.min(zeroRect.height || surface.offsetHeight || 160, availH);

      const inSelection = anchor.closest('[data-panel="selection"]') !== null;
      const inDock = anchor.closest('[data-panel="dock"]') !== null;
      const selBox = inSelection ? (resolvedAnchors?.selectionBox ?? null) : null;
      const barRect = inSelection && selectionEl ? selectionEl.getBoundingClientRect() : null;
      const placement = computePopoverPlacement({
        anchor: {
          left: anchorRect.left,
          top: anchorRect.top,
          width: anchorRect.width,
          height: anchorRect.height,
        },
        popW,
        popH,
        minLeft,
        maxRight,
        minTop,
        maxBottom,
        gap: POPOVER_GAP,
        preferRight: surface.classList.contains('miref-select-list') && !surface.classList.contains('miref-stepper-list'),
        preferAbove: inDock,
        centerOnAnchor: anchor.matches(CENTERED_POPOVERS) || surface.classList.contains('miref-stepper-list'),
        bar: barRect
          ? { left: barRect.left, top: barRect.top, width: barRect.width, height: barRect.height }
          : null,
        selectionBox: selBox ? [selBox[0] + vvOffsetLeft, selBox[1] + vvOffsetTop, selBox[2], selBox[3]] : null,
        keepClearOfSelection: anchor.dataset.nodeId?.endsWith(':adjust:popover') ?? false,
      });

      surface.style.left = `${Math.round(placement.left - cbLeft)}px`;
      surface.style.top = `${Math.round(placement.top - cbTop)}px`;
      surface.style.maxHeight = `${Math.floor(placement.maxHeight)}px`;
      surface.scrollTop = scrollTop;
    }
  }

  /** A phone sheet: full width, its bottom just above the bottom chrome, growing up to the top bar. */
  function placePhoneSheet(
    surface: HTMLElement,
    phoneBottom: HTMLElement,
    anchorRect: DOMRect,
    minLeft: number,
    availW: number,
    minTop: number,
  ): void {
    // Full width on a phone held upright; on its side a sheet keeps a readable width over its trigger.
    const width = Math.min(availW, PHONE_SHEET_MAX_WIDTH);
    const left = clamp(anchorRect.left + anchorRect.width / 2 - width / 2, minLeft, minLeft + availW - width);
    surface.classList.add('is-phone-sheet');
    surface.style.position = 'fixed';
    surface.style.left = '0px';
    surface.style.top = '0px';
    surface.style.right = 'auto';
    surface.style.bottom = 'auto';
    surface.style.zIndex = '60';
    surface.style.overflowY = 'auto';
    surface.style.width = `${Math.floor(width)}px`;
    surface.style.maxWidth = `${Math.floor(width)}px`;
    const zero = surface.getBoundingClientRect();
    const bottom = phoneBottom.getBoundingClientRect().top - POPOVER_GAP;
    const maxH = Math.max(120, bottom - minTop - PHONE_TOPBAR_CLEARANCE);
    surface.style.maxHeight = `${Math.floor(maxH)}px`;
    const h = Math.min(surface.getBoundingClientRect().height || surface.offsetHeight || 200, maxH);
    surface.style.left = `${Math.round(left - zero.left)}px`;
    surface.style.top = `${Math.round(bottom - h - zero.top)}px`;
  }

  /**
   * A sideways-scrolling row (the phone style bar): fades the edge that has more content, so a cut row reads as
   * scrollable (spec 2026-11-22). The flags go on the row and on its wrapper: the phone bar's wrapper draws the
   * fade over the row, since a mask on the row would clip the row's popover sheets too.
   */
  function edgeFade(node: HTMLElement) {
    const update = () => {
      const max = node.scrollWidth - node.clientWidth;
      const start = node.scrollLeft > 1 ? 'true' : 'false';
      const end = max - node.scrollLeft > 1 ? 'true' : 'false';
      node.dataset.fadeStart = start;
      node.dataset.fadeEnd = end;
      const wrap = node.parentElement;
      if (wrap?.classList.contains('miref-phone-bar')) {
        wrap.dataset.fadeStart = start;
        wrap.dataset.fadeEnd = end;
      }
    };
    update();
    node.addEventListener('scroll', update, { passive: true });
    const ro = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(update);
    ro?.observe(node);
    const mo = typeof MutationObserver === 'undefined' ? null : new MutationObserver(update);
    mo?.observe(node, { childList: true, subtree: true });
    for (const child of node.children) ro?.observe(child);
    return {
      destroy() {
        node.removeEventListener('scroll', update);
        ro?.disconnect();
        mo?.disconnect();
      },
    };
  }

  // Apply App.themeCss() into a managed <style> tag in document.head.
  $effect(() => {
    void revision;
    void localRev;
    const css = app.themeCss();
    if (typeof document === 'undefined') return;
    let styleEl = document.head.querySelector<HTMLStyleElement>('style[data-miref-theme]');
    if (!styleEl) {
      styleEl = document.createElement('style');
      styleEl.setAttribute('data-miref-theme', '');
      document.head.appendChild(styleEl);
    }
    if (styleEl.textContent !== css) {
      styleEl.textContent = css;
    }
  });

  onMount(() => {
    const updateViewport = () => {
      const vv = window.visualViewport;
      viewportWidth = vv ? vv.width : window.innerWidth;
      viewportHeight = vv ? vv.height : window.innerHeight;
      layoutWidth = window.innerWidth;
      layoutHeight = window.innerHeight;
      vvOffsetTop = vv ? vv.offsetTop : 0;
      vvOffsetLeft = vv ? vv.offsetLeft : 0;
      hasVisualViewport = Boolean(vv);
      measureSafeInsets();
      repositionPopovers();
    };
    const mq = typeof window.matchMedia === 'function' ? window.matchMedia('(pointer: coarse)') : null;
    const mqHover = typeof window.matchMedia === 'function' ? window.matchMedia('(any-hover: hover)') : null;
    const updateCoarse = () => {
      coarsePointer = mq ? mq.matches : false;
      anyHover = mqHover && mqHover.media !== 'not all' ? mqHover.matches : true;
    };
    updateViewport();
    updateCoarse();
    const onPopState = () => {
      if (backIgnorePop) {
        backIgnorePop = false;
        syncBackEntry(phoneOverlay !== null);
        return;
      }
      if (!backArmed) return;
      backArmed = false;
      const top = phoneOverlay;
      if (top) closePhoneOverlay(top);
    };
    const scheduleEdgeLeave = () => {
      edgeHideGen += 1;
      const generation = edgeHideGen;
      if (edgeHideTimer !== null) window.clearTimeout(edgeHideTimer);
      edgeHideTimer = window.setTimeout(() => {
        edgeHideTimer = null;
        if (edgeHideGen === generation) {
          edgeTop = edgeWant[0];
          edgeBottom = edgeWant[1];
          edgeLeft = edgeWant[2];
          edgeRight = edgeWant[3];
        }
      }, EDGE_LEAVE_MS);
    };
    const onPointerMove = (e: PointerEvent) => {
      if (isPhone || !hoverCapable || e.pointerType === 'touch') return;
      const x = e.clientX - vvOffsetLeft;
      const y = e.clientY - vvOffsetTop;
      const w = viewportWidth;
      const h = viewportHeight;
      if (w <= 0 || h <= 0) return;
      const target = e.target instanceof Element ? e.target : null;
      const pinned = effectiveChromePinned;
      const topZone = (edgeTop || pinned ? TOP_CHROME_ZONE : EDGE_TRIGGER) + safeInsets.top;
      const bottomZone = (edgeBottom || pinned ? (dockStacked ? BOTTOM_STACKED_ZONE : BOTTOM_CHROME_ZONE) : EDGE_TRIGGER) + safeInsets.bottom;
      const leftZone = layers ? (edgeLeft || pinned ? LEFT_PANEL_ZONE : EDGE_TRIGGER) + safeInsets.left : 0;
      const rightZone = properties ? (edgeRight || pinned ? RIGHT_PANEL_ZONE : EDGE_TRIGGER) + safeInsets.right : 0;
      let top = y <= topZone || Boolean(target?.closest('.miref-slot-topbar-left, .miref-slot-topbar-right, .miref-slot-topbar-following'));
      let bottom = y >= h - bottomZone || Boolean(target?.closest('.miref-slot-dock, .miref-slot-pages, .miref-slot-bottom-right'));
      let left = leftZone > 0 && (x <= leftZone || Boolean(target?.closest('.miref-slot-layers')));
      let right = rightZone > 0 && (x >= w - rightZone || Boolean(target?.closest('.miref-slot-properties')));
      if ((e.buttons & 0b11111) !== 0 && !target?.closest('.miref-panels')) {
        top &&= edgeTop;
        bottom &&= edgeBottom;
        left &&= edgeLeft;
        right &&= edgeRight;
      }
      if (leftPanelHold && left) leftPanelHold = false;
      if (rightPanelHold && right) rightPanelHold = false;
      edgeWant = [top, bottom, left, right];
      if (top || bottom || left || right) {
        edgeHideGen += 1;
        if (edgeHideTimer !== null) {
          window.clearTimeout(edgeHideTimer);
          edgeHideTimer = null;
        }
        edgeTop ||= top;
        edgeBottom ||= bottom;
        edgeLeft ||= left;
        edgeRight ||= right;
      }
      if ((edgeTop && !top) || (edgeBottom && !bottom) || (edgeLeft && !left) || (edgeRight && !right)) {
        scheduleEdgeLeave();
      }
    };
    const onPointerDownCapture = (e: PointerEvent) => {
      focusViaPointer = true;
      if (isPhone || !hoverCapable || e.pointerType !== 'touch' || effectiveChromePinned) return;
      const target = e.target instanceof Element ? e.target : null;
      if (target?.closest('.miref-panels')) return;
      const x = e.clientX - vvOffsetLeft;
      const y = e.clientY - vvOffsetTop;
      const w = viewportWidth;
      const h = viewportHeight;
      if (w <= 0 || h <= 0) return;
      const top = y <= EDGE_TRIGGER + safeInsets.top;
      const bottom = y >= h - EDGE_TRIGGER - safeInsets.bottom;
      const left = layers !== null && x <= EDGE_TRIGGER + safeInsets.left;
      const right = properties !== null && x >= w - EDGE_TRIGGER - safeInsets.right;
      if (top || bottom || left || right) {
        edgeTop ||= top;
        edgeBottom ||= bottom;
        edgeLeft ||= left;
        edgeRight ||= right;
      } else {
        edgeTop = false;
        edgeBottom = false;
        edgeLeft = false;
        edgeRight = false;
      }
    };
    const onPointerLeave = () => {
      if (isPhone || !hoverCapable) return;
      edgeWant = [false, false, false, false];
      if (edgeTop || edgeBottom || edgeLeft || edgeRight) scheduleEdgeLeave();
    };
    const updateFocusEdge = () => {
      const active = rootEl?.ownerDocument.activeElement;
      if (!(active instanceof Element) || !rootEl?.contains(active)) {
        focusEdge = null;
        return;
      }
      const inUse = !focusViaPointer || active.matches('textarea, input, [contenteditable="true"]');
      focusEdge = inUse ? slotEdgeFor(active) : null;
    };
    const updateListEdge = () => {
      const openList = rootEl?.querySelector('.miref-select-list, .miref-stepper-list') ?? null;
      listEdge = slotEdgeFor(openList);
    };
    const onFocusOut = () => queueMicrotask(updateFocusEdge);
    const onKeyDownCapture = () => {
      focusViaPointer = false;
    };
    window.addEventListener('popstate', onPopState);
    window.addEventListener('resize', updateViewport);
    window.addEventListener('pointermove', onPointerMove, true);
    window.addEventListener('pointerdown', onPointerDownCapture, true);
    rootEl?.ownerDocument.addEventListener('mouseleave', onPointerLeave);
    rootEl?.addEventListener('focusin', updateFocusEdge);
    rootEl?.addEventListener('focusout', onFocusOut);
    window.addEventListener('keydown', onKeyDownCapture, true);
    window.visualViewport?.addEventListener('resize', updateViewport);
    window.visualViewport?.addEventListener('scroll', updateViewport);
    mq?.addEventListener?.('change', updateCoarse);
    if (mqHover && mqHover.media !== 'not all') {
      mqHover.addEventListener?.('change', updateCoarse);
    }

    let mo: MutationObserver | null = null;
    const onScrollCapture = (event: Event) => {
      // A list scrolls its options in place. Re-measuring it can reset that scroll position.
      if (event.target instanceof Element && event.target.matches('.miref-select-list')) return;
      repositionPopovers();
    };
    if (rootEl) {
      rootEl.addEventListener('scroll', onScrollCapture, true);
      if (typeof MutationObserver !== 'undefined') {
        mo = new MutationObserver(() => {
          measureSafeInsets();
          repositionPopovers();
          updateListEdge();
        });
        mo.observe(rootEl, { childList: true, subtree: true });
      }
    }

    return () => {
      if (edgeHideTimer !== null) window.clearTimeout(edgeHideTimer);
      window.removeEventListener('popstate', onPopState);
      window.removeEventListener('resize', updateViewport);
      window.removeEventListener('pointermove', onPointerMove, true);
      window.removeEventListener('pointerdown', onPointerDownCapture, true);
      rootEl?.ownerDocument.removeEventListener('mouseleave', onPointerLeave);
      rootEl?.removeEventListener('focusin', updateFocusEdge);
      rootEl?.removeEventListener('focusout', onFocusOut);
      window.removeEventListener('keydown', onKeyDownCapture, true);
      window.visualViewport?.removeEventListener('resize', updateViewport);
      window.visualViewport?.removeEventListener('scroll', updateViewport);
      mq?.removeEventListener?.('change', updateCoarse);
      mqHover?.removeEventListener?.('change', updateCoarse);
      rootEl?.removeEventListener('scroll', onScrollCapture, true);
      mo?.disconnect();
    };
  });

  const panelMap = $derived.by(() => {
    void revision;
    void localRev;
    const names = hintedNames ?? app.panels();
    hintedNames = null;
    const map = new Map<string, UiNode>();
    for (const name of names) {
      const raw = app.panel(name);
      if (!raw) {
        cachedRaw.delete(name);
        cachedNodes.delete(name);
        continue;
      }
      if (cachedRaw.get(name) === raw) {
        const prev = cachedNodes.get(name);
        if (prev) {
          map.set(name, prev);
          continue;
        }
      }
      try {
        const node = JSON.parse(raw) as UiNode;
        cachedRaw.set(name, raw);
        cachedNodes.set(name, node);
        map.set(name, node);
      } catch {
        warnUnknownOnce(`invalid-json:${name}`);
      }
    }
    return map;
  });

  const topBar = $derived(panelMap.get('topBar') ?? null);
  const pages = $derived(panelMap.get('pages') ?? null);
  const camera = $derived(panelMap.get('camera') ?? null);
  const minimap = $derived(isPhone ? null : (panelMap.get('minimap') ?? null));
  const player = $derived(panelMap.get('player') ?? null);
  const playerPosition = $derived.by(() => {
    // Camera and move previews can change on a frame even when the player tree is unchanged.
    void revision;
    void localRev;
    if (!player) return null;
    return playerBarPosition(app, [playerWidth, playerHeight], {
      left: vvOffsetLeft, top: vvOffsetTop, width: viewportWidth, height: viewportHeight,
    }, safeInsets);
  });
  const slideshow = $derived(panelMap.get('slideshow') ?? null);
  const toasts = $derived(panelMap.get('toasts') ?? null);
  const share = $derived(panelMap.get('share') ?? null);
  const empty = $derived(panelMap.get('empty') ?? null);
  const overlay = $derived(panelMap.get('overlay') ?? null);

  // Step 2 edit panels. On phone (< 600px) layers are hidden and mainMenu is a bottom sheet (spec 2026-11-22).
  const dock = $derived(panelMap.get('dock') ?? null);
  const selection = $derived(panelMap.get('selection') ?? null);
  const contextMenu = $derived(panelMap.get('contextMenu') ?? null);
  const properties = $derived(panelMap.get('properties') ?? null);
  const comments = $derived(panelMap.get('comments') ?? null);
  const itemComments = $derived(panelMap.get('itemComments') ?? null);
  const layers = $derived(isPhone ? null : (panelMap.get('layers') ?? null));
  const mainMenu = $derived(panelMap.get('mainMenu') ?? null);
  const settings = $derived(panelMap.get('settings') ?? null);
  const importMedia = $derived(panelMap.get('importMedia') ?? null);
  const importChoice = $derived(panelMap.get('importChoice') ?? null);
  const importProgress = $derived(panelMap.get('importProgress') ?? null);
  const palette = $derived(panelMap.get('palette') ?? null);
  // v2 dialogs (stubs until v2-manage-export / v2-gesture-scene-hud fill their trees).
  const manageImages = $derived(panelMap.get('manageImages') ?? null);
  const exportImages = $derived(panelMap.get('exportImages') ?? null);
  const helpOverlay = $derived(panelMap.get('helpOverlay') ?? null);
  // Keep the highlighted palette row visible while ↑/↓ move through a list longer than 10 rows.
  $effect(() => {
    if (!palette) return;
    void palette.children;
    queueMicrotask(() => {
      document.querySelector('[data-panel="palette"] .miref-btn.is-selected')?.scrollIntoView({ block: 'nearest' });
    });
  });

  function hasOpenPopover(node: UiNode | null): boolean {
    if (!node) return false;
    if (isPopoverWidget(node.widget)) {
      if (node.widget.open) return true;
      if (hasOpenPopover(node.widget.trigger)) return true;
    }
    return node.children.some((c) => hasOpenPopover(c));
  }

  let lastHoverSent: boolean | null = null;
  $effect(() => {
    const next = hoverCapable;
    if (lastHoverSent !== next) {
      lastHoverSent = next;
      app.setHoverCapable?.(next);
      localRev += 1;
    }
  });

  const effectiveChromePinned = $derived.by(() => {
    void revision;
    void localRev;
    if (isPhone || !hoverCapable) return true;
    return chromePinnedOverride ?? chromePinned ?? app.chromePinned?.() ?? true;
  });

  let prevEffectivePinned = true;
  let prevHasLayers = false;
  let prevHasProperties = false;
  $effect(() => {
    const pinnedNow = effectiveChromePinned;
    const layersNow = Boolean(layers && !isPhone);
    const propsNow = Boolean(properties && !isPhone);
    if (pinnedNow || (prevEffectivePinned && !pinnedNow)) {
      leftPanelHold = false;
      rightPanelHold = false;
    } else {
      if (!prevHasLayers && layersNow) leftPanelHold = true;
      else if (!layersNow) leftPanelHold = false;
      if (!prevHasProperties && propsNow) rightPanelHold = true;
      else if (!propsNow) rightPanelHold = false;
    }
    prevEffectivePinned = pinnedNow;
    prevHasLayers = layersNow;
    prevHasProperties = propsNow;
  });

  const hasMenu = $derived(Boolean(mainMenu || contextMenu));
  const topRevealed = $derived(
    effectiveChromePinned || edgeTop || hasMenu || focusEdge === 'top' || listEdge === 'top' || hasOpenPopover(topBar),
  );
  const bottomRevealed = $derived(
    effectiveChromePinned ||
      edgeBottom ||
      hasMenu ||
      focusEdge === 'bottom' ||
      listEdge === 'bottom' ||
      hasOpenPopover(dock) ||
      hasOpenPopover(pages),
  );
  const leftRevealed = $derived(
    effectiveChromePinned ||
      edgeLeft ||
      leftPanelHold ||
      hasMenu ||
      focusEdge === 'left' ||
      listEdge === 'left' ||
      hasOpenPopover(layers),
  );
  const rightRevealed = $derived(
    effectiveChromePinned ||
      edgeRight ||
      rightPanelHold ||
      hasMenu ||
      focusEdge === 'right' ||
      listEdge === 'right' ||
      hasOpenPopover(properties),
  );

  const dockStacked = $derived(!isPhone && dock !== null && (viewportWidth < DOCK_SHARED_ROW_MIN_W || isTouch));

  /**
   * The top phone menu or sheet, which Escape / the Android back button closes (spec 2026-11-22): the app menu
   * sheet, then a context menu, a bar's menu or sheet, then the properties sheet. Null off a phone.
   */
  const phoneOverlay = $derived(topPhoneOverlay({
    isPhone,
    mainMenu,
    contextMenu,
    bars: [['topBar', topBar], ['pages', pages], ['camera', camera], ['selection', selection], ['dock', dock]],
    properties,
    comments,
    itemComments,
  }));

  function closePhoneOverlay(top: PhoneOverlay): void {
    if (top.close === 'click') emitUi(top.panel, top.id, null);
    else emitUiKey(top.panel, top.id, 'Escape', 'Escape', 0, '');
  }

  // Escape that bubbled out of a bar unhandled closes the top phone menu or sheet. WebKit does not focus a button
  // on click, so focus sits on the bar itself (e.g. the dock toolbar), outside the popover's own Escape handler, and
  // the page keyboard skips keys on panels (QA 22/11: the More sheet stayed open on iPhone).
  function handlePanelsKeyDown(e: KeyboardEvent): void {
    if (!e.defaultPrevented && !e.isComposing && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey
      && e.target instanceof Element && e.target.closest('[data-panel="player"]')) {
      const step = e.key === 'ArrowLeft' ? 'player:prev-frame'
        : e.key === 'ArrowRight' ? 'player:next-frame' : null;
      if (step) {
        e.preventDefault();
        e.stopPropagation();
        emitUi('player', step, null);
        return;
      }
    }
    if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
    const t = e.target;
    if (t instanceof Element && t.closest('input, textarea, [contenteditable="true"]')) return;
    const top = phoneOverlay;
    if (!top) return;
    e.preventDefault();
    e.stopPropagation();
    closePhoneOverlay(top);
  }

  // Android back: while a phone menu or sheet is open the page holds one extra history entry, so back closes the
  // sheet instead of leaving the board. Closed another way, the entry is dropped again (its popstate is ignored).
  let backArmed = false;
  let backIgnorePop = false;
  function syncBackEntry(open: boolean): void {
    if (typeof window === 'undefined' || typeof history === 'undefined' || backIgnorePop) return;
    if (open && !backArmed) {
      history.pushState({ ...(history.state ?? {}), mirefSheet: true }, '');
      backArmed = true;
    } else if (!open && backArmed) {
      backArmed = false;
      backIgnorePop = true;
      history.back();
    }
  }
  $effect(() => {
    syncBackEntry(phoneOverlay !== null);
  });

  const resolvedAnchors = $derived.by<PanelAnchors | null>(() => {
    void revision;
    void localRev;
    if (anchorsOverride !== undefined) return anchorsOverride;
    if (anchors !== undefined) return anchors;
    if (!selection && !contextMenu && !itemComments) return null;
    if (typeof app.overlay !== 'function') return null;
    return parsePanelAnchors(app.overlay());
  });

  // Track rendered dimensions of anchored floating panels so clamping stays exact.
  $effect(() => {
    const el = selectionEl;
    if (!el) return;
    const update = () => {
      const w = el.offsetWidth;
      const h = el.offsetHeight;
      if (w > 0 && h > 0 && (Math.abs(w - selectionSize[0]) > 0.5 || Math.abs(h - selectionSize[1]) > 0.5)) {
        selectionSize = [w, h];
      }
    };
    update();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  });

  function splitContextMenu(root: UiNode): {
    primary: UiNode;
    submenu: UiNode | null;
    submenu2: UiNode | null;
  } {
    let submenu: UiNode | null = null;
    let submenu2: UiNode | null = null;
    const children: UiNode[] = [];
    for (const child of root.children) {
      if (child.id === 'ctx:submenu') {
        submenu = child;
      } else if (child.id === 'ctx:submenu2') {
        submenu2 = child;
      } else {
        children.push(child);
      }
    }
    return { primary: { ...root, children }, submenu, submenu2 };
  }

  function firstMenuItemOffset(surface: HTMLElement): number {
    const first = surface.querySelector<HTMLElement>('button, [role="menuitem"]');
    if (!first) return 6;
    const sr = surface.getBoundingClientRect();
    const fr = first.getBoundingClientRect();
    return Math.max(0, fr.top - sr.top);
  }

  $effect(() => {
    const el = contextMenuEl;
    const subEl = contextSubmenuEl;
    const sub2El = contextSubmenu2El;
    const menu = contextMenu;
    void localRev;
    if (!el) return;
    const update = () => {
      const { width, height } = el.getBoundingClientRect();
      const w = Math.ceil(width);
      const h = Math.ceil(height);
      if (w > 0 && h > 0 && (Math.abs(w - contextMenuSize[0]) > 0.5 || Math.abs(h - contextMenuSize[1]) > 0.5)) {
        contextMenuSize = [w, h];
      }
      if (menu) {
        const parts = splitContextMenu(menu);
        const anchor1 = parts.submenu?.anchor;
        if (anchor1) {
          const row = el.querySelector<HTMLElement>(`[data-node-id="${CSS.escape(anchor1)}"]`);
          contextSubAnchorOffset = row ? row.getBoundingClientRect().top - el.getBoundingClientRect().top : null;
        } else {
          contextSubAnchorOffset = null;
        }
        const anchor2 = parts.submenu2?.anchor;
        if (anchor2 && subEl) {
          const row = subEl.querySelector<HTMLElement>(`[data-node-id="${CSS.escape(anchor2)}"]`);
          contextSub2AnchorOffset = row ? row.getBoundingClientRect().top - subEl.getBoundingClientRect().top : null;
        } else {
          contextSub2AnchorOffset = null;
        }
      }
      if (subEl) {
        const sw = Math.ceil(subEl.getBoundingClientRect().width) || subEl.offsetWidth;
        const sh = Math.max(subEl.offsetHeight, subEl.scrollHeight + 2);
        if (sw > 0 && sh > 0) {
          contextSubmenuSize = [sw, sh];
          contextSubFirstItemOffset = firstMenuItemOffset(subEl);
        }
      }
      if (sub2El) {
        const sw = Math.ceil(sub2El.getBoundingClientRect().width) || sub2El.offsetWidth;
        const sh = Math.max(sub2El.offsetHeight, sub2El.scrollHeight + 2);
        if (sw > 0 && sh > 0) {
          contextSubmenu2Size = [sw, sh];
          contextSub2FirstItemOffset = firstMenuItemOffset(sub2El);
        }
      }
    };
    update();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(update);
    ro.observe(el);
    if (subEl) ro.observe(subEl);
    if (sub2El) ro.observe(sub2El);
    return () => ro.disconnect();
  });

  $effect(() => {
    const barEl = mainMenuBarEl;
    const dropEl = mainDropdownEl;
    const subEl = mainSubmenuEl;
    void mainMenu;
    const update = () => {
      if (barEl) {
        const r = barEl.getBoundingClientRect();
        const activeBtn = barEl.querySelector<HTMLElement>('.is-selected');
        const activeLeft = activeBtn ? activeBtn.getBoundingClientRect().left - vvOffsetLeft : null;
        mainMenuBarRect = {
          top: r.top - vvOffsetTop,
          bottom: r.bottom - vvOffsetTop,
          left: r.left - vvOffsetLeft,
          activeLeft,
        };
      }
      if (dropEl) {
        const w = dropEl.offsetWidth;
        const h = dropEl.offsetHeight;
        if (w > 0 && h > 0) mainDropdownSize = [w, h];
        const activeRow = dropEl.querySelector<HTMLElement>('.miref-btn.is-selected');
        mainSubAnchorTop = activeRow ? activeRow.getBoundingClientRect().top - vvOffsetTop : null;
      }
      if (subEl) {
        const w = subEl.offsetWidth;
        const h = subEl.scrollHeight || subEl.offsetHeight;
        if (w > 0 && h > 0) {
          mainSubmenuSize = [w, h + 2];
          mainSubFirstItemOffset = firstMenuItemOffset(subEl);
        }
      }
    };
    update();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(update);
    if (barEl) ro.observe(barEl);
    if (dropEl) ro.observe(dropEl);
    if (subEl) ro.observe(subEl);
    return () => ro.disconnect();
  });

  // Reposition any open Popover / Select lists when panels, anchors, or visual viewport change.
  $effect(() => {
    void panelMap;
    void resolvedAnchors;
    void viewportWidth;
    void viewportHeight;
    void vvOffsetTop;
    void vvOffsetLeft;
    void selectionPos;
    measureSafeInsets();
    queueMicrotask(() => repositionPopovers());
    const raf = typeof requestAnimationFrame === 'function' ? requestAnimationFrame(() => repositionPopovers()) : 0;
    return () => {
      if (raf && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(raf);
    };
  });

  // Desktop/tablet selection toolbar position from E5 overlay anchors (`selectionBox`, `topLabelLift`).
  const barKind = $derived<'selection' | 'toolOptions'>(resolvedAnchors?.selectionBox ? 'selection' : 'toolOptions');
  $effect.pre(() => {
    barKindNow = barKind;
  });

  const selectionPos = $derived.by(() => {
    const home = selectionHome;
    const moved = barPlaces[barKind];
    if (!moved) return home;
    // A moved bar stays where the user put it, clamped inside the window (also after a resize).
    const [barW, barH] = selectionSize;
    const minLeft = safeInsets.left + POPOVER_MARGIN;
    const minTop = safeInsets.top + POPOVER_MARGIN;
    return {
      left: Math.round(clamp(moved[0], minLeft, Math.max(minLeft, viewportWidth - safeInsets.right - POPOVER_MARGIN - barW))),
      top: Math.round(clamp(moved[1], minTop, Math.max(minTop, viewportHeight - safeInsets.bottom - POPOVER_MARGIN - barH))),
    };
  });

  const itemCommentPos = $derived.by(() => {
    const [x, y, w] = resolvedAnchors?.selectionBox ?? [viewportWidth / 2, TOPBAR_CLEARANCE, 0, 0];
    const minLeft = safeInsets.left + PANEL_MARGIN;
    const maxRight = viewportWidth - safeInsets.right - PANEL_MARGIN;
    const width = Math.min(304, maxRight - minLeft);
    const right = x + w + POPOVER_GAP;
    const left = right + width <= maxRight ? right : x - POPOVER_GAP - width;
    const minTop = safeInsets.top + TOPBAR_CLEARANCE;
    const maxBottom = viewportHeight - safeInsets.bottom - PANEL_MARGIN;
    const top = clamp(y, minTop, Math.max(minTop, maxBottom - 240));
    return { left: clamp(left, minLeft, maxRight - width), top, width, maxHeight: maxBottom - top };
  });

  let selectionPinCache: SelectionBarPin | null = null;
  const selectionHome = $derived.by(() => {
    const result = placeSelectionBar(
      {
        box: resolvedAnchors?.selectionBox ?? null,
        topLabelLift: resolvedAnchors?.topLabelLift ?? 0,
        barSize: selectionSize,
        viewportWidth,
        viewportHeight,
        safeInsets,
        dockStacked,
        editing: isTextEditing,
        editKey: resolvedAnchors?.selectionEditKey,
      },
      selectionPinCache,
    );
    selectionPinCache = result.pin;
    return result.pos;
  });

  // Desktop/tablet context menu position from E5 overlay anchor (`contextMenuAt`).
  const contextMenuPos = $derived.by(() => {
    const [menuW, menuH] = contextMenuSize;
    const minLeft = safeInsets.left + MENU_MARGIN;
    const maxLeft = Math.max(minLeft, viewportWidth - safeInsets.right - MENU_MARGIN - menuW);
    const minTop = safeInsets.top + MENU_MARGIN;
    const maxTop = Math.max(minTop, viewportHeight - safeInsets.bottom - MENU_MARGIN - menuH);
    const at = resolvedAnchors?.contextMenuAt;
    if (!at) {
      return {
        left: Math.round(clamp((viewportWidth - menuW) / 2, minLeft, maxLeft)),
        top: Math.round(clamp((viewportHeight - menuH) / 2, minTop, maxTop)),
      };
    }
    return {
      left: Math.round(clamp(at[0], minLeft, maxLeft)),
      top: Math.round(clamp(at[1], minTop, maxTop)),
    };
  });

  // Desktop/tablet main menu dropdown & submenu placement clamped inside the visual viewport.
  const mainDropdownPos = $derived.by(() => {
    const [dropW, dropH] = mainDropdownSize;
    const minLeft = safeInsets.left + PANEL_MARGIN;
    const maxLeft = Math.max(minLeft, viewportWidth - safeInsets.right - PANEL_MARGIN - dropW);
    const top = Math.max(safeInsets.top + TOPBAR_CLEARANCE, mainMenuBarRect.bottom + POPOVER_GAP);
    const maxH = Math.max(120, viewportHeight - safeInsets.bottom - PANEL_MARGIN - top);
    const rawLeft = mainMenuBarRect.activeLeft ?? mainMenuBarRect.left;
    const left = clamp(rawLeft, minLeft, maxLeft);
    return {
      left: Math.round(left),
      top: Math.round(top),
      maxHeight: Math.floor(Math.min(maxH, Math.max(dropH, maxH))),
    };
  });

  const contextSubmenuPos = $derived.by(() => {
    const [menuW] = contextMenuSize;
    const [subW, subH] = contextSubmenuSize;
    const minLeft = safeInsets.left + MENU_MARGIN;
    const maxRight = viewportWidth - safeInsets.right - MENU_MARGIN;
    const parentLeft = contextMenuPos.left;
    // Leave room for Organize's next column before the user hovers a nested row.
    const hasNestedTrigger = contextMenu?.children.find((child) => child.id === 'ctx:submenu')
      ?.children.some((child) => child.id.startsWith('ctx:sub:'));
    const preferLeft = hasNestedTrigger && parentLeft - minLeft > maxRight - parentLeft - menuW;
    return placeSubmenu({
      parentLeft,
      parentWidth: menuW,
      rowTop: contextMenuPos.top + (contextSubAnchorOffset ?? 6),
      firstItemOffset: contextSubFirstItemOffset,
      subWidth: subW,
      subHeight: subH,
      minLeft,
      maxRight,
      minTop: safeInsets.top + MENU_MARGIN,
      maxBottom: viewportHeight - safeInsets.bottom - MENU_MARGIN,
      gap: POPOVER_GAP,
      preferredSide: preferLeft ? 'left' : 'right',
    });
  });

  const contextSubmenu2Pos = $derived.by(() => {
    const [subW] = contextSubmenuSize;
    const [sub2W, sub2H] = contextSubmenu2Size;
    return placeSubmenu({
      parentLeft: contextSubmenuPos.left,
      parentWidth: subW,
      rowTop: contextSubmenuPos.top + (contextSub2AnchorOffset ?? 6),
      firstItemOffset: contextSub2FirstItemOffset,
      subWidth: sub2W,
      subHeight: sub2H,
      minLeft: safeInsets.left + MENU_MARGIN,
      maxRight: viewportWidth - safeInsets.right - MENU_MARGIN,
      minTop: safeInsets.top + MENU_MARGIN,
      maxBottom: viewportHeight - safeInsets.bottom - MENU_MARGIN,
      gap: POPOVER_GAP,
      preferredSide: contextSubmenuPos.flipped ? 'left' : 'right',
    });
  });

  const mainSubmenuPos = $derived.by(() => {
    const [dropW] = mainDropdownSize;
    const [subW, subH] = mainSubmenuSize;
    return placeSubmenu({
      parentLeft: mainDropdownPos.left,
      parentWidth: dropW,
      rowTop: mainSubAnchorTop ?? mainDropdownPos.top + 6,
      firstItemOffset: mainSubFirstItemOffset,
      subWidth: subW,
      subHeight: subH,
      minLeft: safeInsets.left + POPOVER_MARGIN,
      maxRight: viewportWidth - safeInsets.right - POPOVER_MARGIN,
      minTop: mainDropdownPos.top,
      maxBottom: viewportHeight - safeInsets.bottom - POPOVER_MARGIN,
      gap: POPOVER_GAP,
    });
  });

  function childById(root: UiNode | null, id: string): UiNode | null {
    if (!root) return null;
    return root.children.find((c) => c.id === id) ?? null;
  }

  function textOf(node: UiNode | null): string {
    if (!node || node.widget.type !== 'text') return '';
    return typeof node.widget.text === 'string' ? node.widget.text : '';
  }

  function extractTitle(root: UiNode, titleId: string): { title: string; bodyChildren: UiNode[] } {
    let title = '';
    const bodyChildren: UiNode[] = [];
    for (const child of root.children) {
      if (child.id === titleId && child.widget.type === 'text' && typeof child.widget.text === 'string') {
        title = child.widget.text;
      } else {
        bodyChildren.push(child);
      }
    }
    return { title, bodyChildren };
  }

  function keepSelectionBarFocus(event: Event): void {
    const target = event.target;
    if (target instanceof Element && target.closest('input, textarea')) return;
    event.preventDefault();
  }

  function handleSelectionPointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepSelectionBarFocus(event);
  }

  function handleDismissKeyDown(event: KeyboardEvent, panel: string, closeId: string): void {
    if (event.key === 'Escape') {
      event.stopPropagation();
      emitUi(panel, closeId, null);
    }
  }

  /**
   * Phone sheets are modal dialogs (`aria-modal`): focus moves in on open (unless the text sink is editing, which
   * keeps its keyboard), Tab stays inside, and focus goes back where it was when the sheet closes.
   */
  function modalSheet(node: HTMLElement) {
    const doc = node.ownerDocument;
    const before = doc.activeElement as HTMLElement | null;
    const editing = before?.matches?.('[data-miref-text-sink]') === true;
    if (!editing) node.focus({ preventScroll: true });
    const focusables = () =>
      [...node.querySelectorAll<HTMLElement>(
        'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
      )].filter((el) => el.getClientRects().length > 0);
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Tab') return;
      const items = focusables();
      if (items.length === 0) {
        e.preventDefault();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = doc.activeElement;
      if (e.shiftKey && (active === first || active === node)) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && (active === last || !node.contains(active))) {
        e.preventDefault();
        first.focus();
      }
    };
    node.addEventListener('keydown', onKey);
    return {
      destroy() {
        node.removeEventListener('keydown', onKey);
        const active = doc.activeElement;
        const lost = !active || active === doc.body || node.contains(active) || !active.isConnected;
        if (!editing && lost && before?.isConnected) before.focus({ preventScroll: true });
      },
    };
  }
</script>

{#snippet commentBody(node: UiNode, panel: 'comments' | 'itemComments', closeId: string)}
  {@const parsed = extractTitle(node, 'comments:title')}
  <div class="miref-side-panel-head">
    <h2 class="miref-side-panel-title" data-node-id="comments:title">{parsed.title}</h2>
    <button
      type="button"
      class="miref-icon-btn"
      aria-label={labels().close ?? (parsed.title || undefined)}
      data-node-id={closeId}
      onclick={() => emitUi(panel, closeId, null)}
    >
      <Icon name="close.svg" size="sm" />
    </button>
  </div>
  <div class="miref-side-panel-body miref-comment-body">
    <NodeRenderer node={{ ...node, children: parsed.bodyChildren }} {panel} />
  </div>
{/snippet}

{#snippet commentSheet(node: UiNode, panel: 'comments' | 'itemComments', closeId: string)}
  <div
    class="miref-sheet-backdrop"
    role="presentation"
    data-panel={panel}
    onpointerdown={stopCanvasEvent}
    ontouchstart={stopCanvasEvent}
    onclick={(e) => {
      if (e.target === e.currentTarget) emitUi(panel, closeId, null);
    }}
    onkeydown={(e) => handleDismissKeyDown(e, panel, closeId)}
  >
    <div
      class="miref-sheet"
      role="dialog"
      aria-modal="true"
      aria-label={textOf(childById(node, 'comments:title')) || undefined}
      tabindex="-1"
      data-sheet={panel}
      use:modalSheet
    >
      <div class="miref-sheet-handle" aria-hidden="true"></div>
      {@render commentBody(node, panel, closeId)}
    </div>
  </div>
{/snippet}

<div
  class="miref-panels"
  bind:this={rootEl}
  role="presentation"
  onkeydown={handlePanelsKeyDown}
  data-touch={isTouch ? 'true' : 'false'}
  data-phone={isPhone ? 'true' : 'false'}
  data-phone-landscape={isPhoneLandscape ? 'true' : 'false'}
  data-text-editing={isTextEditing ? 'true' : 'false'}
  data-has-dock={dock ? 'true' : 'false'}
  data-dock-stacked={dockStacked ? 'true' : 'false'}
  data-has-properties={(properties || comments) && !isPhone ? 'true' : 'false'}
  data-has-layers={layers && !isPhone ? 'true' : 'false'}
  data-chrome-pinned={effectiveChromePinned ? 'true' : 'false'}
  data-edge-top={topRevealed ? 'true' : 'false'}
  data-edge-bottom={bottomRevealed ? 'true' : 'false'}
  data-edge-left={leftRevealed ? 'true' : 'false'}
  data-edge-right={rightRevealed ? 'true' : 'false'}
  style:--vv-top={`${vvOffsetTop}px`}
  style:--vv-left={`${vvOffsetLeft}px`}
  style:--vv-w={hasVisualViewport ? `${viewportWidth}px` : undefined}
  style:--vv-h={hasVisualViewport ? `${viewportHeight}px` : undefined}
>
  <div class="miref-safe-probe" aria-hidden="true" bind:this={safeProbeEl}></div>

  {#if empty}
    <div class="miref-slot-empty" data-panel="empty">
      <NodeRenderer node={empty} panel="empty" />
    </div>
  {/if}

  {#if topBar && !hidePhoneChrome}
    {@const left = topBar.children[0] ?? null}
    {@const right = topBar.children[1] ?? null}
    {@const following = topBar.children[2] ?? null}
    {#if isPhone}
      <div class="miref-topbar-phone" data-panel="topBar">
        {#if left}
          <div class="miref-slot-topbar-left">
            <NodeRenderer node={left} panel="topBar" />
          </div>
        {/if}
        {#if right}
          <div class="miref-slot-topbar-right">
            <NodeRenderer node={right} panel="topBar" />
          </div>
        {/if}
        {#if following}
          <div class="miref-slot-topbar-following">
            <NodeRenderer node={following} panel="topBar" />
          </div>
        {/if}
      </div>
    {:else}
      {#if left}
        <div class="miref-slot-topbar-left" data-panel="topBar">
          <NodeRenderer node={left} panel="topBar" />
        </div>
      {/if}
      {#if right}
        <div class="miref-slot-topbar-right" data-panel="topBar">
          <NodeRenderer node={right} panel="topBar" />
        </div>
      {/if}
      {#if following}
        <div class="miref-slot-topbar-following" data-panel="topBar">
          <NodeRenderer node={following} panel="topBar" />
        </div>
      {/if}
    {/if}
  {/if}

  {#if isPhone}
    {#if !hidePhoneChrome && (pages || camera || selection || dock)}
      <!-- Phone (spec 2026-11-22): a control row (page chip left, undo/redo/zoom right) over one tool bar; the style
           bar takes the tool bar's place while something is selected. On its side, all of it shares one line. -->
      <div
        class="miref-bottom-phone"
        class:has-bar={Boolean(selection || dock)}
        class:is-landscape={isPhoneLandscape}
      >
        {#if pages}
          <div class="miref-phone-pages" data-panel="pages">
            <NodeRenderer node={pages} panel="pages" />
          </div>
        {/if}
        {#if camera}
          <div class="miref-phone-camera" data-panel="camera">
            <NodeRenderer node={camera} panel="camera" />
          </div>
        {/if}
        {#if selection}
          <div class="miref-phone-bar">
            <div
              class="miref-slot-selection miref-selection-bar is-phone"
              role="toolbar"
              tabindex="-1"
              data-panel="selection"
              use:edgeFade
              onpointerdown={handleSelectionPointerDown}
              onmousedown={keepSelectionBarFocus}
              ontouchstart={stopCanvasEvent}
            >
              <NodeRenderer node={selection} panel="selection" inRow={true} />
            </div>
          </div>
        {:else if dock}
          <div
            class="miref-phone-bar miref-slot-dock is-phone"
            role="presentation"
            data-panel="dock"
            onpointerdown={stopCanvasEvent}
            ontouchstart={stopCanvasEvent}
          >
            <NodeRenderer node={dock} panel="dock" />
          </div>
        {/if}
      </div>
    {/if}
  {:else}
    {#if pages}
      <div class="miref-slot-pages" data-panel="pages">
        <NodeRenderer node={pages} panel="pages" />
      </div>
    {/if}
    {#if dock}
      <div
        class="miref-slot-dock"
        role="presentation"
        data-panel="dock"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
      >
        <NodeRenderer node={dock} panel="dock" />
      </div>
    {/if}
    {#if minimap || camera}
      <div class="miref-slot-bottom-right">
        {#if minimap}
          <div class="miref-panel-minimap" data-panel="minimap">
            <NodeRenderer node={minimap} panel="minimap" />
          </div>
        {/if}
        {#if camera}
          <div data-panel="camera">
            <NodeRenderer node={camera} panel="camera" />
          </div>
        {/if}
      </div>
    {/if}
    {#if selection}
      <div
        class="miref-slot-selection miref-selection-bar"
        role="toolbar"
        tabindex="-1"
        data-panel="selection"
        bind:this={selectionEl}
        style:left={`${selectionPos.left}px`}
        style:top={`${selectionPos.top}px`}
        onpointerdown={handleSelectionPointerDown}
        onmousedown={keepSelectionBarFocus}
        ontouchstart={stopCanvasEvent}
      >
        <NodeRenderer node={selection} panel="selection" inRow={true} />
      </div>
    {/if}
  {/if}

  {#if layers}
    {@const titleText = textOf(childById(layers, 'layers:title'))}
    {@const shortcutNode = childById(layers, 'layers:shortcut')}
    {@const tabsNode = childById(layers, 'layers:tabs')}
    {@const searchNode = childById(layers, 'layers:search')}
    {@const listNode = childById(layers, 'layers:list')}
    {@const footNode = childById(layers, 'layers:foot')}
    <div
      class="miref-side-panel miref-slot-layers"
      role="presentation"
      data-panel="layers"
      onpointerdown={stopCanvasEvent}
      ontouchstart={stopCanvasEvent}
      onkeydown={(e) => handleDismissKeyDown(e, 'layers', 'layers:close')}
    >
      <div class="miref-side-panel-head">
        <div class="miref-side-panel-title-wrap">
          <Icon name="layers.svg" size="sm" />
          <h2 class="miref-side-panel-title" data-node-id="layers:title">{titleText}</h2>
          {#if shortcutNode && !isTouch}
            <NodeRenderer node={shortcutNode} panel="layers" inRow={true} />
          {/if}
        </div>
        <button
          type="button"
          class="miref-icon-btn"
          aria-label={labels().close ?? (titleText || undefined)}
          data-node-id="layers:close"
          onpointerdown={stopCanvasEvent}
          onclick={() => emitUi('layers', 'layers:close', null)}
        >
          <Icon name="close.svg" size="sm" />
        </button>
      </div>
      {#if tabsNode}
        <div class="miref-side-panel-band">
          <NodeRenderer node={tabsNode} panel="layers" />
        </div>
      {/if}
      {#if searchNode}
        <div class="miref-side-panel-band is-search">
          <NodeRenderer node={searchNode} panel="layers" />
        </div>
      {/if}
      <div class="miref-side-panel-body miref-layers-list" use:layerDrag={{ emit: emitUi }}>
        {#if listNode}
          <NodeRenderer node={listNode} panel="layers" />
        {/if}
      </div>
      {#if footNode}
        <div class="miref-side-panel-foot">
          <NodeRenderer node={footNode} panel="layers" />
        </div>
      {/if}
    </div>
  {/if}

  {#if properties}
    {@const parsed = extractTitle(properties, 'properties:title')}
    {@const bodyNode = { ...properties, children: parsed.bodyChildren }}
    {#if isPhone}
      <div
        class="miref-sheet-backdrop"
        role="presentation"
        data-panel="properties"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
        onclick={(e) => {
          if (e.target === e.currentTarget) emitUi('properties', 'properties:close', null);
        }}
        onkeydown={(e) => handleDismissKeyDown(e, 'properties', 'properties:close')}
      >
        <div
          class="miref-sheet miref-sheet-properties"
          role="dialog"
          aria-modal="true"
          aria-label={parsed.title || undefined}
          tabindex="-1"
          data-sheet="properties"
          use:modalSheet
          onpointerdown={stopCanvasEvent}
          ontouchstart={stopCanvasEvent}
        >
          <div class="miref-sheet-handle" aria-hidden="true"></div>
          <div class="miref-side-panel-head">
            <h2 class="miref-side-panel-title" data-node-id="properties:title">{parsed.title}</h2>
            <button
              type="button"
              class="miref-icon-btn"
              aria-label={labels().close ?? (parsed.title || undefined)}
              data-node-id="properties:close"
              onpointerdown={stopCanvasEvent}
              onclick={() => emitUi('properties', 'properties:close', null)}
            >
              <Icon name="close.svg" size="sm" />
            </button>
          </div>
          <div class="miref-side-panel-body miref-properties-body">
            <NodeRenderer node={bodyNode} panel="properties" />
          </div>
        </div>
      </div>
    {:else}
      <div
        class="miref-side-panel miref-slot-properties"
        role="presentation"
        data-panel="properties"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
        onkeydown={(e) => handleDismissKeyDown(e, 'properties', 'properties:close')}
      >
        <div class="miref-side-panel-head">
          <h2 class="miref-side-panel-title" data-node-id="properties:title">{parsed.title}</h2>
          <button
            type="button"
            class="miref-icon-btn"
            aria-label={labels().close ?? (parsed.title || undefined)}
            data-node-id="properties:close"
            onpointerdown={stopCanvasEvent}
            onclick={() => emitUi('properties', 'properties:close', null)}
          >
            <Icon name="close.svg" size="sm" />
          </button>
        </div>
        <div class="miref-side-panel-body miref-properties-body">
          <NodeRenderer node={bodyNode} panel="properties" />
        </div>
      </div>
    {/if}
  {/if}

  {#if isPhone}
    {#if itemComments}
      {@render commentSheet(itemComments, 'itemComments', 'comments:item-close')}
    {:else if comments}
      {@render commentSheet(comments, 'comments', 'comments:close')}
    {/if}
  {:else}
    {#if comments}
      <div
        class="miref-side-panel miref-slot-properties"
        role="presentation"
        data-panel="comments"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
        onkeydown={(e) => handleDismissKeyDown(e, 'comments', 'comments:close')}
      >
        {@render commentBody(comments, 'comments', 'comments:close')}
      </div>
    {/if}
    {#if itemComments}
      <div
        class="miref-side-panel miref-item-comments"
        role="presentation"
        data-panel="itemComments"
        style:left={`${itemCommentPos.left}px`}
        style:top={`${itemCommentPos.top}px`}
        style:width={`${itemCommentPos.width}px`}
        style:max-height={`${itemCommentPos.maxHeight}px`}
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
        onkeydown={(e) => handleDismissKeyDown(e, 'itemComments', 'comments:item-close')}
      >
        {@render commentBody(itemComments, 'itemComments', 'comments:item-close')}
      </div>
    {/if}
  {/if}

  {#if player}
    <div
      class="miref-slot-player"
      data-panel="player"
      data-anchored={app.playerPosition ? '' : undefined}
      bind:offsetWidth={playerWidth}
      bind:offsetHeight={playerHeight}
      style:left={playerPosition ? `${playerPosition[0]}px` : undefined}
      style:top={playerPosition ? `${playerPosition[1]}px` : undefined}
      style:visibility={app.playerPosition && !playerPosition ? 'hidden' : undefined}
    >
      <NodeRenderer node={player} panel="player" />
    </div>
  {/if}

  {#if slideshow}
    {@const exit = childById(slideshow, 'slideshow:exit')}
    {@const prev = childById(slideshow, 'slideshow:prev')}
    {@const next = childById(slideshow, 'slideshow:next')}
    {@const hud = childById(slideshow, 'slideshow:hud')}
    {@const countdown = childById(slideshow, 'slideshow:countdown')}
    {#if exit}
      <div
        class="miref-slot-slideshow-exit"
        role="presentation"
        data-panel="slideshow"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
      >
        <div class="miref-island">
          <NodeRenderer node={exit} panel="slideshow" inRow={true} />
        </div>
      </div>
    {/if}
    {#if prev}
      <div class="miref-slot-slideshow-prev" data-panel="slideshow">
        <div class="miref-island">
          <NodeRenderer node={prev} panel="slideshow" inRow={true} />
        </div>
      </div>
    {/if}
    {#if next}
      <div class="miref-slot-slideshow-next" data-panel="slideshow">
        <div class="miref-island">
          <NodeRenderer node={next} panel="slideshow" inRow={true} />
        </div>
      </div>
    {/if}
    {#if hud}
      <div class="miref-slot-slideshow-hud" data-panel="slideshow">
        <NodeRenderer node={hud} panel="slideshow" />
      </div>
    {/if}
    {#if countdown}
      <NodeRenderer node={countdown} panel="slideshow" />
    {/if}
  {/if}

  {#if toasts}
    {#if toasts.id === 'toasts'}
      {#each toasts.children as child (child.id)}
        {#if child.id === 'toasts:alerts'}
          <div class="miref-slot-toasts-alerts" data-panel="toasts">
            <NodeRenderer node={child} panel="toasts" />
          </div>
        {:else}
          <div class="miref-slot-toasts-stack" data-panel="toasts">
            <NodeRenderer node={child} panel="toasts" />
          </div>
        {/if}
      {/each}
    {:else}
      <div class="miref-slot-toasts-stack" data-panel="toasts">
        <NodeRenderer node={toasts} panel="toasts" />
      </div>
    {/if}
  {/if}

  <!-- The idle menu bar (desktop's always-on bar) is not drawn on a phone: the sheet shows once a category is open. -->
  {#if mainMenu && isPhone && mainMenu.children.length > 1}
    {@const barNode = mainMenu.children[0] ?? null}
    {@const dropdownNode = mainMenu.children[1] ?? null}
    {@const submenuNode = mainMenu.children[2] ?? null}
    <!-- Phone: the app menu (opened by the brand button) is a bottom sheet: categories on top, then the open
         category's items and its submenu. -->
    <div
      class="miref-sheet-backdrop"
      role="presentation"
      data-panel="mainMenu"
      onpointerdown={stopCanvasEvent}
      ontouchstart={stopCanvasEvent}
      onclick={(e) => {
        if (e.target === e.currentTarget) emitUi('mainMenu', 'menu:close', null);
      }}
      onkeydown={(e) => handleDismissKeyDown(e, 'mainMenu', 'menu:close')}
    >
      <div
        class="miref-sheet miref-sheet-menu"
        role="dialog"
        aria-modal="true"
        aria-label={labels().appMenu ?? undefined}
        tabindex="-1"
        data-sheet="mainMenu"
        use:modalSheet
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
      >
        <div class="miref-sheet-handle" aria-hidden="true"></div>
        <div class="miref-side-panel-head">
          {#if barNode}
            <div class="miref-sheet-menu-bar" use:edgeFade>
              <NodeRenderer node={barNode} panel="mainMenu" />
            </div>
          {/if}
          <button
            type="button"
            class="miref-icon-btn"
            aria-label={labels().close ?? undefined}
            data-node-id="menu:close"
            onpointerdown={stopCanvasEvent}
            onclick={() => emitUi('mainMenu', 'menu:close', null)}
          >
            <Icon name="close.svg" size="sm" />
          </button>
        </div>
        <div class="miref-side-panel-body miref-sheet-menu-body">
          {#if submenuNode}
            <NodeRenderer node={submenuNode} panel="mainMenu" />
          {:else if dropdownNode}
            <NodeRenderer node={dropdownNode} panel="mainMenu" />
          {/if}
        </div>
      </div>
    </div>
  {:else if mainMenu && !isPhone}
    {@const barNode = mainMenu.children[0] ?? null}
    {@const dropdownNode = mainMenu.children[1] ?? null}
    {@const submenuNode = mainMenu.children[2] ?? null}
    <div
      class="miref-menu-backdrop"
      class:is-idle={!dropdownNode}
      role="presentation"
      data-panel="mainMenu"
      onpointerdown={stopCanvasEvent}
      ontouchstart={stopCanvasEvent}
      onclick={(e) => {
        if (e.target === e.currentTarget) emitUi('mainMenu', 'menu:close', null);
      }}
      onkeydown={(e) => handleDismissKeyDown(e, 'mainMenu', 'menu:close')}
    >
      {#if barNode}
        <div
          class="miref-slot-mainmenu-bar"
          role="presentation"
          bind:this={mainMenuBarEl}
          onpointerdown={stopCanvasEvent}
          ontouchstart={stopCanvasEvent}
        >
          <NodeRenderer node={barNode} panel="mainMenu" />
        </div>
      {/if}
      {#if dropdownNode}
        <div
          class="miref-menu-surface miref-slot-mainmenu-dropdown"
          role="presentation"
          bind:this={mainDropdownEl}
          style:left={`${mainDropdownPos.left}px`}
          style:top={`${mainDropdownPos.top}px`}
          onpointerdown={stopCanvasEvent}
          ontouchstart={stopCanvasEvent}
        >
          <NodeRenderer node={dropdownNode} panel="mainMenu" />
        </div>
      {/if}
      {#if submenuNode}
        <div
          class="miref-menu-surface miref-slot-mainmenu-submenu"
          role="presentation"
          bind:this={mainSubmenuEl}
          style:left={`${mainSubmenuPos.left}px`}
          style:top={`${mainSubmenuPos.top}px`}
          onpointerdown={stopCanvasEvent}
          ontouchstart={stopCanvasEvent}
        >
          <NodeRenderer node={submenuNode} panel="mainMenu" />
        </div>
      {/if}
    </div>
  {/if}

  {#if contextMenu}
    {#if isPhone}
      {@const headNode = childById(contextMenu, 'ctx:head')}
      {@const headText = textOf(headNode)}
      {@const bodyMenu = headNode
        ? { ...contextMenu, children: contextMenu.children.filter((c) => c.id !== 'ctx:head') }
        : contextMenu}
      <div
        class="miref-sheet-backdrop"
        role="presentation"
        data-panel="contextMenu"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
        onclick={(e) => {
          if (e.target === e.currentTarget) emitUi('contextMenu', 'ctx:close', null);
        }}
        onkeydown={(e) => handleDismissKeyDown(e, 'contextMenu', 'ctx:close')}
      >
        <div
          class="miref-sheet miref-sheet-context"
          role="dialog"
          aria-modal="true"
          aria-label={headText || undefined}
          tabindex="-1"
          data-sheet="contextMenu"
          use:modalSheet
          onpointerdown={stopCanvasEvent}
          ontouchstart={stopCanvasEvent}
        >
          <div class="miref-sheet-handle" aria-hidden="true"></div>
          <div class="miref-side-panel-head">
            <h2 class="miref-side-panel-title" data-node-id="ctx:head">{headText}</h2>
            <button
              type="button"
              class="miref-icon-btn"
              aria-label={labels().close ?? (headText || undefined)}
              data-node-id="ctx:close"
              onpointerdown={stopCanvasEvent}
              onclick={() => emitUi('contextMenu', 'ctx:close', null)}
            >
              <Icon name="close.svg" size="sm" />
            </button>
          </div>
          <div class="miref-side-panel-body miref-context-sheet-body">
            <NodeRenderer node={bodyMenu} panel="contextMenu" />
          </div>
        </div>
      </div>
    {:else}
      {@const ctxParts = splitContextMenu(contextMenu)}
      <div
        class="miref-menu-backdrop"
        role="presentation"
        data-panel="contextMenu"
        onpointerdown={stopCanvasEvent}
        ontouchstart={stopCanvasEvent}
        onclick={(e) => {
          if (e.target === e.currentTarget) emitUi('contextMenu', 'ctx:close', null);
        }}
        onkeydown={(e) => handleDismissKeyDown(e, 'contextMenu', 'ctx:close')}
      >
        <div
          class="miref-menu-surface miref-slot-contextmenu"
          class:is-item={contextMenu.id === 'ctx:item'}
          role="presentation"
          bind:this={contextMenuEl}
          style:left={`${contextMenuPos.left}px`}
          style:top={`${contextMenuPos.top}px`}
          onpointerdown={stopCanvasEvent}
          ontouchstart={stopCanvasEvent}
        >
          <NodeRenderer node={ctxParts.primary} panel="contextMenu" />
        </div>
        {#if ctxParts.submenu}
          <div
            class="miref-menu-surface miref-slot-context-submenu"
            role="presentation"
            bind:this={contextSubmenuEl}
            style:left={`${contextSubmenuPos.left}px`}
            style:top={`${contextSubmenuPos.top}px`}
            onpointerdown={stopCanvasEvent}
            ontouchstart={stopCanvasEvent}
          >
            <NodeRenderer node={ctxParts.submenu} panel="contextMenu" />
          </div>
        {/if}
        {#if ctxParts.submenu2}
          <div
            class="miref-menu-surface miref-slot-context-submenu"
            role="presentation"
            bind:this={contextSubmenu2El}
            style:left={`${contextSubmenu2Pos.left}px`}
            style:top={`${contextSubmenu2Pos.top}px`}
            onpointerdown={stopCanvasEvent}
            ontouchstart={stopCanvasEvent}
          >
            <NodeRenderer node={ctxParts.submenu2} panel="contextMenu" />
          </div>
        {/if}
      </div>
    {/if}
  {/if}

  {#if share}
    <div data-panel="share">
      <NodeRenderer node={share} panel="share" />
    </div>
  {/if}

  {#if settings}
    <div class="miref-panel-settings" data-panel="settings">
      <NodeRenderer node={settings} panel="settings" />
    </div>
  {/if}

  {#if importMedia}
    <div class="miref-panel-import-media" data-panel="importMedia">
      <NodeRenderer node={importMedia} panel="importMedia" />
    </div>
  {/if}

  {#if importChoice}
    <div class="miref-panel-import-choice" data-panel="importChoice">
      <NodeRenderer node={importChoice} panel="importChoice" />
    </div>
  {/if}
  {#if palette}
    <div class="miref-panel-palette" data-panel="palette">
      <NodeRenderer node={palette} panel="palette" />
    </div>
  {/if}
  {#if manageImages}
    <div class="miref-panel-manage-images" data-panel="manageImages">
      <NodeRenderer node={manageImages} panel="manageImages" />
    </div>
  {/if}
  {#if exportImages}
    <div class="miref-panel-export-images" data-panel="exportImages">
      <NodeRenderer node={exportImages} panel="exportImages" />
    </div>
  {/if}
  {#if helpOverlay}
    <div class="miref-panel-help-overlay" data-panel="helpOverlay">
      <NodeRenderer node={helpOverlay} panel="helpOverlay" />
    </div>
  {/if}
  {#if importProgress}
    <div class="miref-panel-import-progress" data-panel="importProgress">
      <NodeRenderer node={importProgress} panel="importProgress" />
    </div>
  {/if}

  {#if overlay}
    <!-- Focus mode hides the chrome; the core's exit button sits bottom right (other panels are never drawn). -->
    <div class="miref-slot-overlay" data-panel="overlay">
      {#if overlay.widget.type === 'island'}
        <NodeRenderer node={overlay} panel="overlay" />
      {:else}
        <div class="miref-island">
          <NodeRenderer node={overlay} panel="overlay" inRow={true} />
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .miref-comment-body {
    padding: 10px 12px;
  }

  .miref-side-panel.miref-item-comments {
    bottom: auto;
    z-index: 27;
  }

  /* Command palette: 560 px wide, top-centred, at most 10 rows (32 px each) before the list scrolls. */
  :global([data-panel='palette'] .miref-dialog-backdrop) {
    align-items: flex-start;
    padding-top: calc(12vh + var(--safe-top));
  }
  :global([data-panel='palette'] .miref-dialog) {
    width: min(560px, 100%);
  }
  :global([data-panel='palette'] .miref-menu) {
    max-height: 320px;
    overflow-y: auto;
  }
</style>
