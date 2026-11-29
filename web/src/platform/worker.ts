// Worker-safe entry: the media worker opens its own IndexedDB connection and writes a Blob with the same code as
// the page (`putBlobEntry`). No `window`, no DOM. The page then calls `BlobStore.adopt` with the returned size.
import { putBlobEntry } from './blobStore';
import { openDb } from './db';

export { StorageQuotaError, isQuotaError } from './blobStore';

export async function putBlobFromWorker(board: string, hash: string, data: Blob | Uint8Array, factory?: IDBFactory): Promise<number> {
  const db = await openDb(factory);
  try {
    return (await putBlobEntry(db, board, hash, data)).size;
  } finally {
    db.close();
  }
}
