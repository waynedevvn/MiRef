// KeyStore: 32 random bytes (the iroh secret key), wrapped at rest with a non-extractable AES-GCM CryptoKey.
// Both live in `keys`. The raw bytes leave this module only through `loadOrCreate`, for the caller that starts the app.
import { done, getOne } from './db';

const WRAP = 'wrap';
const NODE = 'node';

interface Wrapped { iv: Uint8Array; ct: ArrayBuffer }

export class KeyStore {
  constructor(private db: IDBDatabase, private c: Crypto = crypto) {}

  private async wrapKey(): Promise<CryptoKey> {
    const have = await getOne<CryptoKey>(this.db, 'keys', WRAP);
    if (have) return have;
    const k = await this.c.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
    const tx = this.db.transaction('keys', 'readwrite');
    tx.objectStore('keys').put(k, WRAP);
    await done(tx);
    return k;
  }

  /** The device key, created on first use. */
  async loadOrCreate(): Promise<Uint8Array> {
    const wrap = await this.wrapKey();
    const stored = await getOne<Wrapped>(this.db, 'keys', NODE);
    if (stored) {
      try {
        const pt = await this.c.subtle.decrypt({ name: 'AES-GCM', iv: stored.iv as BufferSource }, wrap, stored.ct);
        if (pt.byteLength === 32) return new Uint8Array(pt);
      } catch { /* damaged: make a new node */ }
    }
    const raw = this.c.getRandomValues(new Uint8Array(32));
    const iv = this.c.getRandomValues(new Uint8Array(12));
    const ct = await this.c.subtle.encrypt({ name: 'AES-GCM', iv }, wrap, raw);
    const tx = this.db.transaction('keys', 'readwrite');
    tx.objectStore('keys').put({ iv, ct } satisfies Wrapped, NODE);
    await done(tx);
    return raw;
  }
}
