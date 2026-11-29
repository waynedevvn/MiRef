// On-screen collapsible diagnostics panel shown only when `?debug=canvas` is active.
// Pure DOM (outside web/src/ui) so it stays out of locale/text lints, adds zero cost when off,
// sits above board chrome, and never blocks touches outside its own box.
import type { CanvasDiagReport } from './debug';

const MiB = 1024 * 1024;
const MIN_REFRESH_MS = 200;
const POLL_MS = 500;

const mb = (bytes: number) => (bytes / MiB).toFixed(2);

export class CanvasDebugPanel {
  private root: HTMLDivElement;
  private summaryEl: HTMLSpanElement;
  private bodyEl: HTMLPreElement;
  private copyBtn: HTMLButtonElement;
  private toggleBtn: HTMLButtonElement;
  private fallbackArea: HTMLTextAreaElement | null = null;
  private collapsed = false;
  private lastPaint = 0;
  private pendingTimer: ReturnType<typeof setTimeout> | undefined;
  private copyResetTimer: ReturnType<typeof setTimeout> | undefined;
  private pollTimer: ReturnType<typeof setInterval> | undefined;
  private destroyed = false;

  constructor(private doc: Document, private getReport: () => CanvasDiagReport) {
    const root = doc.createElement('div');
    root.dataset.mirefCanvasDebug = 'panel';
    root.style.cssText = [
      'position:fixed',
      'top:max(4px, env(safe-area-inset-top, 0px))',
      'left:6px',
      'right:6px',
      'z-index:9999',
      'pointer-events:none',
      'font-family:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace',
      'font-size:10.5px',
      'line-height:1.3',
      'color:#eef2f7',
      '-webkit-text-size-adjust:100%',
    ].join(';');

    const card = doc.createElement('div');
    card.dataset.debugCard = 'true';
    card.style.cssText = [
      'pointer-events:auto',
      'display:inline-block',
      'max-width:min(440px, 100%)',
      'background:rgba(14,17,23,0.82)',
      'border:1px solid rgba(255,255,255,0.18)',
      'border-radius:8px',
      'padding:5px 8px',
      'box-shadow:0 4px 16px rgba(0,0,0,0.45)',
      'backdrop-filter:blur(8px)',
      '-webkit-backdrop-filter:blur(8px)',
      'box-sizing:border-box',
    ].join(';');

    const header = doc.createElement('div');
    header.style.cssText = 'display:flex;align-items:center;gap:6px;flex-wrap:nowrap;';

    const summaryEl = doc.createElement('span');
    summaryEl.dataset.debugSummary = 'true';
    summaryEl.style.cssText = 'font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;flex:1 1 auto;';

    const btnCss = [
      'appearance:none',
      '-webkit-appearance:none',
      'border:1px solid rgba(255,255,255,0.25)',
      'background:rgba(255,255,255,0.1)',
      'color:#eef2f7',
      'border-radius:5px',
      'padding:2px 8px',
      'min-height:26px',
      'font:inherit',
      'font-weight:600',
      'cursor:pointer',
      'touch-action:manipulation',
      'flex:0 0 auto',
    ].join(';');

    const copyBtn = doc.createElement('button');
    copyBtn.type = 'button';
    copyBtn.textContent = 'Copy';
    copyBtn.dataset.debugCopy = 'true';
    copyBtn.style.cssText = btnCss;
    copyBtn.addEventListener('click', this.onCopy);

    const toggleBtn = doc.createElement('button');
    toggleBtn.type = 'button';
    toggleBtn.textContent = '-';
    toggleBtn.dataset.debugToggle = 'true';
    toggleBtn.setAttribute('aria-label', 'Toggle canvas diagnostics');
    toggleBtn.setAttribute('aria-expanded', 'true');
    toggleBtn.style.cssText = `${btnCss};min-width:26px;padding:2px 6px;`;
    toggleBtn.addEventListener('click', this.onToggle);

    header.append(summaryEl, copyBtn, toggleBtn);

    const bodyEl = doc.createElement('pre');
    bodyEl.dataset.debugBody = 'true';
    bodyEl.style.cssText = [
      'margin:4px 0 0',
      'padding-top:4px',
      'border-top:1px solid rgba(255,255,255,0.12)',
      'white-space:pre-wrap',
      'word-break:break-word',
      'max-height:42vh',
      'overflow-y:auto',
      '-webkit-overflow-scrolling:touch',
      'font:inherit',
      'user-select:text',
      '-webkit-user-select:text',
    ].join(';');

    card.append(header, bodyEl);
    root.appendChild(card);
    doc.body.appendChild(root);

    this.root = root;
    this.summaryEl = summaryEl;
    this.bodyEl = bodyEl;
    this.copyBtn = copyBtn;
    this.toggleBtn = toggleBtn;

    this.refresh();
    this.pollTimer = setInterval(() => this.refresh(), POLL_MS);
  }

  /** Throttled refresh invoked after canvas renders. */
  notify(): void {
    if (this.destroyed) return;
    const elapsed = performance.now() - this.lastPaint;
    if (elapsed >= MIN_REFRESH_MS) {
      this.refresh();
    } else if (this.pendingTimer === undefined) {
      this.pendingTimer = setTimeout(() => {
        this.pendingTimer = undefined;
        this.refresh();
      }, MIN_REFRESH_MS - elapsed);
    }
  }

  refresh(): void {
    if (this.destroyed) return;
    this.lastPaint = performance.now();
    const report = this.getReport();
    const c = report.counters;
    const r = c.textNullByReason;
    const hasWarn = c.textNullRuns > 0 || c.glErrors > 0 || c.textureUploadsFailed > 0 || c.contextLost || c.textFreshUploadGlErrors > 0;
    this.summaryEl.textContent = `Canvas DBG ${c.textMode} z:${c.zoomPct}% null:${c.textNullRuns} gl:${c.glErrors} fail:${c.textureUploadsFailed}`;
    this.summaryEl.style.color = hasWarn ? '#fbbf24' : '#86efac';

    if (this.collapsed) return;

    const textLines = c.textMode === 'field'
      ? [
          `text mode: field | glyphs: ${c.glyphCount} (${c.glyphPlain} plain, ${c.glyphEvicted} evict) | pages: ${c.glyphPages} (${mb(c.glyphBytes)} MiB)${c.glyphPending ? ' [pending]' : ''} | runs: ${c.textRunsDrawn}`,
        ]
      : [
          `text masks: ${c.textMasksMade} made, ${c.textCached} cached, ${c.textEmptyCached} empty | runs: ${c.textRunsDrawn}/${c.textRunsRequested}`,
          `null runs: ${c.textNullRuns} (empty:${r['empty-cached']} noRaster:${r['no-raster-yet']} destroyed:${r['texture-destroyed']} uploadErr:${r['upload-error']})`,
          `fresh GL-err runs: ${c.textFreshUploadGlErrors} | blank masks: ${c.textBlankMasks}`,
        ];
    const memLine = c.textMode === 'field'
      ? `text mem: ${mb(c.textBytes)} MiB (glyphs) | img mem: ${mb(c.imageBytes)}/${mb(c.imageBudget)} MiB`
      : `text mem: ${mb(c.textBytes)}/${mb(c.textBudget)} MiB | img mem: ${mb(c.imageBytes)}/${mb(c.imageBudget)} MiB`;

    const lines = [
      `zoom: ${c.zoomPct}% (${c.zoom}) | dpr: ${c.dpr} (win ${c.devicePixelRatio}) | maxTex: ${c.maxTextureSize}`,
      ...textLines,
      `GL errs: ${c.glErrors}${c.lastGlError ? ` (${c.lastGlError.name}@${c.lastGlError.tag})` : ''} | upload fails: ${c.textureUploadsFailed} (text:${c.textUploadErrors} img:${c.imageUploadErrors}) | evict: text ${c.evictionsText} / img ${c.evictionsImage}`,
      `ctx: ${c.contextLost ? 'LOST' : 'ok'} (lost:${c.contextLostCount} restored:${c.contextRestoredCount}) | renderer: ${c.renderer}`,
      memLine,
      `ua: ${c.ua.length > 96 ? `${c.ua.slice(0, 93)}...` : c.ua}`,
    ];
    if (report.missingRuns.length > 0) {
      const sample = report.missingRuns
        .slice(0, 6)
        .map((m) => `"${m.text}"@${m.step}[${m.reason}]`)
        .join(', ');
      const extra = report.missingRuns.length > 6 ? ` (+${report.missingRuns.length - 6})` : '';
      lines.push(`missing: ${sample}${extra}`);
    }
    this.bodyEl.textContent = lines.join('\n');
  }

  private onToggle = () => {
    this.collapsed = !this.collapsed;
    this.bodyEl.style.display = this.collapsed ? 'none' : 'block';
    this.toggleBtn.textContent = this.collapsed ? '+' : '-';
    this.toggleBtn.setAttribute('aria-expanded', this.collapsed ? 'false' : 'true');
    if (this.fallbackArea) this.fallbackArea.style.display = this.collapsed ? 'none' : 'block';
    if (!this.collapsed) this.refresh();
  };

  private onCopy = () => {
    const json = JSON.stringify(this.getReport(), null, 2);
    const setLabel = (label: string) => {
      this.copyBtn.textContent = label;
      clearTimeout(this.copyResetTimer);
      this.copyResetTimer = setTimeout(() => {
        if (!this.destroyed) this.copyBtn.textContent = 'Copy';
      }, 1600);
    };

    const fallback = () => {
      if (this.copyViaExecCommand(json)) {
        setLabel('Copied');
      } else {
        this.showManualArea(json);
        setLabel('Select');
      }
    };

    const clip = typeof navigator !== 'undefined' ? navigator.clipboard : undefined;
    if (clip && typeof clip.writeText === 'function') {
      try {
        const p = clip.writeText(json);
        if (p && typeof p.then === 'function') {
          p.then(() => setLabel('Copied'), fallback);
        } else {
          setLabel('Copied');
        }
        return;
      } catch {
        // Fall through to execCommand fallback.
      }
    }
    fallback();
  };

  private copyViaExecCommand(text: string): boolean {
    try {
      const ta = this.doc.createElement('textarea');
      ta.value = text;
      ta.setAttribute('readonly', '');
      ta.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0;';
      this.doc.body.appendChild(ta);
      ta.focus();
      ta.select();
      const ok = this.doc.execCommand('copy');
      ta.remove();
      return ok;
    } catch {
      return false;
    }
  }

  private showManualArea(json: string): void {
    if (!this.fallbackArea) {
      const ta = this.doc.createElement('textarea');
      ta.readOnly = true;
      ta.rows = 4;
      ta.dataset.debugFallback = 'true';
      ta.style.cssText = [
        'width:100%',
        'margin-top:4px',
        'background:rgba(0,0,0,0.5)',
        'color:#eef2f7',
        'border:1px solid rgba(255,255,255,0.2)',
        'border-radius:4px',
        'font:inherit',
        'box-sizing:border-box',
        'user-select:text',
        '-webkit-user-select:text',
      ].join(';');
      this.bodyEl.parentElement?.appendChild(ta);
      this.fallbackArea = ta;
    }
    this.fallbackArea.value = json;
    this.fallbackArea.style.display = 'block';
    this.fallbackArea.focus();
    this.fallbackArea.select();
  }

  destroy(): void {
    this.destroyed = true;
    clearTimeout(this.pendingTimer);
    clearTimeout(this.copyResetTimer);
    clearInterval(this.pollTimer);
    this.copyBtn.removeEventListener('click', this.onCopy);
    this.toggleBtn.removeEventListener('click', this.onToggle);
    this.root.remove();
  }
}
