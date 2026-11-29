// Grid (op 6) as a repeating tile. On desktop (canvas.wgsl) every mark scales with the spacing: dot radius
// 0.95 (minor) or 1.4 (major) spacing/32, line half width spacing/64, a major mark every 4 cells, opacities by
// theme. So one fixed tile of 4 x 4 cells, scaled by spacing / CELL, draws the same picture at any zoom.
import { CanvasSource, Texture, TilingSprite } from 'pixi.js';
import type { GridOp } from './protocol';

/** Tile units per cell. */
const CELL = 32;
/** Texture pixels per tile unit. */
const RES = 4;

const tiles = new Map<string, Texture>();

function tile(style: number, dark: boolean): Texture {
  const key = `${style}:${dark ? 1 : 0}`;
  const held = tiles.get(key);
  if (held && !held.destroyed) return held;
  const size = CELL * 4 * RES;
  const canvas = document.createElement('canvas');
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext('2d')!;
  ctx.scale(RES, RES);
  ctx.fillStyle = '#fff';
  if (style === 1) {
    for (let j = 0; j <= 4; j++) for (let i = 0; i <= 4; i++) {
      const major = i % 4 === 0 && j % 4 === 0;
      ctx.globalAlpha = major ? (dark ? 0.14 : 0.16) : (dark ? 0.075 : 0.09);
      ctx.beginPath();
      ctx.arc(i * CELL, j * CELL, major ? 1.4 : 0.95, 0, Math.PI * 2);
      ctx.fill();
    }
  } else {
    // Each axis is its own layer: where lines cross, coverage is cx + cy - cx*cy (source-over gives exactly that).
    for (let k = 0; k <= 4; k++) {
      const major = k % 4 === 0;
      ctx.globalAlpha = major ? (dark ? 0.09 : 0.1) : (dark ? 0.04 : 0.045);
      ctx.fillRect(k * CELL - 0.5, 0, 1, CELL * 4);
    }
    const across = document.createElement('canvas');
    across.width = size;
    across.height = size;
    const a = across.getContext('2d')!;
    a.scale(RES, RES);
    a.fillStyle = '#fff';
    for (let k = 0; k <= 4; k++) {
      const major = k % 4 === 0;
      a.globalAlpha = major ? (dark ? 0.09 : 0.1) : (dark ? 0.04 : 0.045);
      a.fillRect(0, k * CELL - 0.5, CELL * 4, 1);
    }
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.globalAlpha = 1;
    ctx.drawImage(across, 0, 0);
  }
  // Options at construction: a mipmap flag set later leaves the GL texture incomplete (it samples transparent).
  const source = new CanvasSource({
    resource: canvas,
    autoGenerateMipmaps: true,
    addressMode: 'repeat',
    scaleMode: 'linear',
    mipmapFilter: 'linear',
  });
  const texture = new Texture({ source });
  tiles.set(key, texture);
  return texture;
}

/** Grid colour on desktop: white on the dark theme, #202936 on the light one. */
export const gridColor = (dark: boolean) => (dark ? 0xffffff : 0x202936);

export function makeGrid(): TilingSprite {
  return new TilingSprite({ texture: Texture.WHITE, width: 1, height: 1 });
}

export function drawGrid(sprite: TilingSprite, op: GridOp, dark: boolean) {
  const texture = tile(op.style, dark);
  if (sprite.texture !== texture) sprite.texture = texture;
  sprite.width = op.width;
  sprite.height = op.height;
  const k = op.spacing / CELL / RES;
  sprite.tileScale.set(k, k);
  sprite.tilePosition.set(op.offsetX, op.offsetY);
  sprite.tint = gridColor(dark);
}

/** Context lost: the tile canvases stay, their GPU copies are gone; new textures are made on next use. */
export function dropGridTiles() {
  for (const t of tiles.values()) t.destroy(true);
  tiles.clear();
}
