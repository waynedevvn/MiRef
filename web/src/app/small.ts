// Small copies of a shared board's pictures (`makeSmall` effect), made one after the other behind whatever goes on.
import type { App } from '../api';
import type { SmallCopy } from '../media/types';

export interface SmallDeps {
  read(board: string, hash: string): Promise<Blob | undefined>;
  /** Null where this page makes none (a phone keeps its memory). */
  make: ((source: Blob) => Promise<SmallCopy | null>) | null;
  /** Stores the copy; resolves once it is there. */
  store(board: string, hash: string, bytes: Uint8Array): Promise<void>;
}

export async function makeSmallCopies(app: Pick<App, 'smallMade'>, board: string, assets: string[], deps: SmallDeps): Promise<void> {
  const made: string[] = [];
  if (deps.make) {
    for (const asset of assets) {
      try {
        const source = await deps.read(board, asset);
        const copy = source && await deps.make(source);
        if (!copy) continue;
        if (copy.file && copy.hash) await deps.store(board, copy.hash, copy.file);
        made.push([asset, copy.look, ...(copy.hash ? [copy.hash] : [])].join(' '));
      } catch { /* the others still get theirs */ }
    }
  }
  app.smallMade?.(board, made.join('\n'));
}
