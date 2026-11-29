import { DOMAdapter, Sprite, Texture, TextureSource, type FilterSystem } from 'pixi.js';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AdjustFilter } from '../../src/canvas/adjust-filter';
import { FramePlayer, type PlayerOptions } from '../../src/canvas/player';
import { Kind, Op, type ImageOp, type NodeOp } from '../../src/canvas/protocol';
import { TextureCache, type VisibleImage } from '../../src/canvas/textures';

const sharpen = new Float32Array([0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0.5, 1]);

beforeEach(() => {
  // GlProgram probes precision, but the filter and its bind groups need no renderer.
  vi.spyOn(DOMAdapter.get(), 'createCanvas')
    .mockReturnValue({ getContext: () => null } as unknown as HTMLCanvasElement);
});
afterEach(() => vi.restoreAllMocks());

it('binds the first image source and replaces both bind-group slots on a LOD swap', () => {
  const sprite = new Sprite(Texture.EMPTY);
  const filter = new AdjustFilter(sprite);
  filter.set(sharpen, 0xffffff, false, [0, 0, 1, 1]);
  const group = filter.groups[1];
  expect(group.getResource(1)).toBe(Texture.EMPTY.source);
  const manager = {
    calculateSpriteMatrix: vi.fn(),
    applyFilter: vi.fn(() => {
      expect(group.getResource(1)).toBe(sprite.texture.source);
      expect(group.getResource(2)).toBe(sprite.texture.source.style);
    }),
  };
  const low = new Texture({ source: new TextureSource({ width: 256, height: 128 }) });
  const high = new Texture({ source: new TextureSource({ width: 1024, height: 512 }) });
  try {
    sprite.texture = low;
    filter.apply(manager as unknown as FilterSystem, Texture.EMPTY, high, true);
    sprite.texture = high;
    filter.apply(manager as unknown as FilterSystem, Texture.EMPTY, low, true);
    expect(manager.applyFilter).toHaveBeenCalledTimes(2);
  } finally {
    filter.destroy();
    sprite.destroy();
    low.destroy(true);
    high.destroy(true);
  }
});

it('keeps the grayscale sprite and its completed fade when adjustment is applied and reset', async () => {
  vi.spyOn(FramePlayer.prototype as unknown as { init: () => Promise<void> }, 'init')
    .mockResolvedValue(undefined);
  const player = await FramePlayer.create({ app: {}, phone: false } as PlayerOptions);
  vi.spyOn(player, 'requestRender').mockImplementation(() => {});
  const now = vi.spyOn(performance, 'now').mockReturnValue(1000);
  const texture = new Texture({ source: new TextureSource({ width: 8, height: 8 }) });
  let loadedPrefix: string | undefined;
  const get = (req: VisibleImage) => {
    const prefix = TextureCache.prefix(req.asset, req.nearest, req.gray);
    loadedPrefix ??= prefix;
    return prefix === loadedPrefix ? texture : undefined;
  };
  Object.assign(player, {
    app: { renderer: { width: 32, height: 32 }, render() {} },
    cache: { budgets: {}, beginFrame() {}, get, endFrame() {} },
    text: { bytes: 0, beginFrame() {}, endFrame() {} },
    media: { bytes: () => 0, playing: () => false, update() {} },
  });
  const node: NodeOp = {
    op: Op.NODE, id: 1, parent: 0, kind: Kind.IMAGE, visible: true, z: 0, order: 0,
    a: 1, b: 0, c: 0, d: 1, tx: 0, ty: 0, alpha: 1, tint: 0xffffffff,
  };
  const image: ImageOp = {
    op: Op.IMAGE, id: 1, sourceKind: 0, media: 0, source: 'asset', nativeW: 8, nativeH: 8,
    width: 8, height: 8, cropX: 0, cropY: 0, cropW: 1, cropH: 1, flags: 2, radius: 0,
  };
  const header = { seq: 0, width: 32, height: 32, dpr: 1, flags: 0, clear: 0 };
  player['sync'](player.scene.apply({ header, ops: [node, image] }));
  player['render']();
  const view = player['views'].get(1)!;
  now.mockReturnValue(1200);
  player['render']();

  try {
    expect(view.adjust).toBeInstanceOf(AdjustFilter);
    for (const op of [{ ...image, flags: image.flags | 8, adjust: sharpen }, image, { ...image, flags: 0 }]) {
      player['sync'](player.scene.apply({ header, ops: [op] }));
      player['render']();
      expect(view.sprite?.texture).toBe(texture);
      expect(view.sprite?.visible).toBe(true);
      expect(view.fadeFrom).toBeUndefined();
    }
  } finally {
    player['dropView'](node.id);
    texture.destroy(true);
  }
});
