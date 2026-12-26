// Platform adapters: IndexedDB storage and the device key. Implements `Host` except `wake` (the glue owns it).
import type { Host } from '../api';
import { BlobStore, type BlobPolicy } from './blobStore';
import { openDb } from './db';
import { FileStore } from './fileStore';
import { KeyStore } from './keyStore';

export { BlobStore, FileStore, KeyStore, openDb };
export * from './blobStore';

export type PlatformHost = Omit<Host, 'wake'>;

export interface Platform {
  files: FileStore;
  blobs: BlobStore;
  keys: KeyStore;
  host: PlatformHost;
  /** Phones and tablets: smaller caps (spec 6.4). */
  phone: boolean;
}

export function isPhone(): boolean {
  const nav = typeof navigator === 'undefined' ? undefined : navigator;
  return !!nav && (/Android|iPhone|iPad|iPod|Mobile/i.test(nav.userAgent) || (nav.maxTouchPoints > 1 && /Mac/.test(nav.platform)));
}

export async function openPlatform(opts: { phone?: boolean; factory?: IDBFactory; policy?: Partial<BlobPolicy> } = {}): Promise<Platform> {
  const db = await openDb(opts.factory);
  const phone = opts.phone ?? isPhone();
  const files = await FileStore.load(db);
  const blobs = await BlobStore.load(db, { phone, ...opts.policy });
  const keys = new KeyStore(db);
  void blobs.requestPersist();
  const host: PlatformHost = {
    now: () => Date.now(), // ref-core expects Unix epoch ms
    storeWrite: (n, b) => files.write(n, b),
    blobHas: (_board, hash) => blobs.has(_board, hash),
    blobOpen: (b, h, t) => blobs.open(b, h, t),
    blobWrite: (s, c) => blobs.write(s, c),
    blobClose: (s, ok) => void blobs.close(s, ok),
    blobPut: (b, h, bytes) => blobs.putAndForget(b, h, bytes),
    blobRead: (b, h, o, l) => blobs.readRange(b, h, o, l),
    blobSize: (b, h) => blobs.size(b, h),
    blobNeed: (b, h) => blobs.readOriginal(b, h).catch(() => {}),
  };
  return { files, blobs, keys, host, phone };
}
