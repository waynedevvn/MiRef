import { describe, expect, it } from 'vitest';
import { createMockApp } from '../src/mock';

describe('mock app', () => {
  it('replays a valid frame once after openLink', () => {
    const app = createMockApp();
    expect(app.status().state).toBe('idle');
    app.openLink('https://miref.e18.us/b/x#k', 'Guest');
    expect(app.status().state).toBe('live');
    const frames = app.takeFrames();
    expect(frames.length).toBe(1);
    const view = new DataView(frames[0].buffer, frames[0].byteOffset, frames[0].byteLength);
    expect(view.getUint32(0, true)).toBe(0x4643524d);
    expect(frames[0][frames[0].length - 1]).toBe(8);
    expect(app.takeFrames()).toEqual([]);
  });
  it('serves panel JSON', () => {
    const app = createMockApp();
    expect(app.panels()).toContain('topBar');
    expect(JSON.parse(app.panel('topBar')!).id).toBe('topbar');
    expect(app.panel('nope')).toBeNull();
  });
});
