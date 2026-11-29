import { describe, expect, it } from 'vitest';
import { createHost } from '../../src/app/host';
import type { Platform } from '../../src/platform';

describe('createHost', () => {
  it('board() stays the open board after a boardless (legacy) blob lookup', () => {
    // ref-sync also asks for a blob's legacy boardless entry (`blobHas("", hash)`); a drop right after must still
    // be stored by the media worker under the open board (mf8: it saw "" and the image took the slow path).
    const platform = { host: { blobHas: () => false, blobRead: async () => null } } as unknown as Platform;
    const host = createHost(platform, { wake: () => {}, blobStored: () => {}, progress: () => {} });
    expect(host.board()).toBeNull();
    host.blobHas('board-1', 'a'.repeat(64));
    host.blobHas('', 'a'.repeat(64));
    void host.blobRead('', 'b'.repeat(64), 0, 1);
    expect(host.board()).toBe('board-1');
  });
});
