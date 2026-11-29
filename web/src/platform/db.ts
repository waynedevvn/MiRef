// IndexedDB database `miref-web` (spec 6.4). Small promise helpers, no library.

export const DB_NAME = 'miref-web';
export const DB_VERSION = 1;
export const STORES = ['files', 'blobs', 'mips', 'keys', 'meta'] as const;
export type StoreName = (typeof STORES)[number];

export function openDb(factory: IDBFactory = indexedDB): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = factory.open(DB_NAME, DB_VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      for (const s of STORES) if (!db.objectStoreNames.contains(s)) db.createObjectStore(s);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
    req.onblocked = () => reject(new Error('miref-web database is blocked'));
  });
}

export function req<T>(r: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}

/** Resolves when the transaction has committed. */
export function done(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error('transaction failed'));
    tx.onabort = () => reject(tx.error ?? new Error('transaction aborted'));
  });
}

/** All key/value pairs of a store. */
export async function readAll<T>(db: IDBDatabase, store: StoreName): Promise<Map<string, T>> {
  const tx = db.transaction(store, 'readonly');
  const os = tx.objectStore(store);
  const [keys, values] = await Promise.all([req(os.getAllKeys()), req(os.getAll())]);
  const out = new Map<string, T>();
  keys.forEach((k, i) => out.set(String(k), values[i] as T));
  return out;
}

export async function getOne<T>(db: IDBDatabase, store: StoreName, key: string): Promise<T | undefined> {
  return (await req(db.transaction(store, 'readonly').objectStore(store).get(key))) as T | undefined;
}

export async function putMany(db: IDBDatabase, store: StoreName, entries: [string, unknown][]): Promise<void> {
  const tx = db.transaction(store, 'readwrite');
  const os = tx.objectStore(store);
  for (const [k, v] of entries) os.put(v, k);
  await done(tx);
}
