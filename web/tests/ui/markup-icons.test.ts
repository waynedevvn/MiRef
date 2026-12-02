import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '../../..');
const iconsDir = path.join(repoRoot, 'spikes/gpui-native/assets/icons');
const panelsDir = path.join(repoRoot, 'crates/ref-core/src/panels');
const viteConfigPath = path.join(repoRoot, 'web/vite.config.ts');
const buildWebScriptPath = path.join(repoRoot, 'scripts/build_web.sh');

/** Wave A markup assets shared by desktop GPUI (`build.rs`) and web (Vite `publicDir`). */
const WAVE_A_ICONS = [
  'shape-line.svg',
  'shape-arrow.svg',
  'shape-rect.svg',
  'shape-rounded-rect.svg',
  'shape-ellipse.svg',
  'shape-speech-bubble.svg',
  'shape-star.svg',
  'shape-polygon.svg',
  'width-1.svg',
  'width-2.svg',
  'width-4.svg',
  'width-6.svg',
  'width-9.svg',
  'width-14.svg',
  'width-22.svg',
  'stroke-solid.svg',
  'stroke-dashed.svg',
  'stroke-dotted.svg',
  'stroke-sketchy.svg',
  'heads-none.svg',
  'heads-start.svg',
  'heads-end.svg',
  'heads-both.svg',
  'fill-none.svg',
  'shadow.svg',
];

/** Wave B select, draw-mode and crop-shape icons. */
const WAVE_B_ICONS = [
  'select-rect.svg',
  'select-ellipse.svg',
  'select-lasso.svg',
  'select-smart-lasso.svg',
  'draw-pen.svg',
  'draw-sketch.svg',
  'draw-highlighter.svg',
  'draw-eraser.svg',
  'pen-fine.svg',
  'pen-brush.svg',
  'pen-marker.svg',
  'attach-image.svg',
  'crop-rect.svg',
  'crop-ellipse.svg',
  'crop-lasso.svg',
];

describe('shared markup icons', () => {
  it('ships every Wave A/B markup icon and exposes it to web builds', () => {
    const missing = [...WAVE_A_ICONS, ...WAVE_B_ICONS].filter((name) => !fs.existsSync(path.join(iconsDir, name)));
    expect(missing).toEqual([]);

    const viteConfig = fs.readFileSync(viteConfigPath, 'utf8');
    expect(viteConfig).toContain("publicDir: '../spikes/gpui-native/assets'");

    const buildScript = fs.readFileSync(buildWebScriptPath, 'utf8');
    expect(buildScript).toContain('cp spikes/gpui-native/assets/icons/*');
  });

  it('keeps the shared 24x24 currentColor icon convention', () => {
    for (const name of [...WAVE_A_ICONS, ...WAVE_B_ICONS]) {
      const svg = fs.readFileSync(path.join(iconsDir, name), 'utf8');
      expect(svg, name).toContain('viewBox="0 0 24 24"');
      expect(svg, name).toContain('stroke="currentColor"');
      expect(svg.trimEnd().endsWith('</svg>'), name).toBe(true);
    }
  });

  it('wires every Wave B icon into ref-core panel trees', () => {
    const dockRs = fs.readFileSync(path.join(panelsDir, 'dock.rs'), 'utf8');
    const selectionRs = fs.readFileSync(path.join(panelsDir, 'selection.rs'), 'utf8');
    const combined = `${dockRs}\n${selectionRs}`;

    // Wave A preview assets stay shipped for older clients, but the line menu now draws core
    // `StrokeRow` geometry instead of these raster icons, so only Wave B is asserted here.
    for (const name of WAVE_B_ICONS) {
      expect(combined, `${name} must be referenced by ref-core panel builders`).toContain(`"${name}"`);
    }
  });
});
