import { expect, test } from '@playwright/test';

// Real browser: data written before a reload is there after it.
test('files, blob and key survive a real reload', async ({ page }) => {
  await page.goto('/');
  const first = await page.evaluate(async () => {
    const m = await import(/* @vite-ignore */ '/src/platform/' + 'index.ts');
    const p = await m.openPlatform({ phone: false });
    p.host.storeWrite('doc', new Uint8Array([4, 5, 6]));
    await p.files.flush();
    const s = p.host.blobOpen('b', 'h', 1000);
    p.host.blobWrite(s, new Uint8Array(1000).fill(7));
    await p.blobs.close(s, true);
    return { has: p.host.blobHas('b', 'h'), key: Array.from(await p.keys.loadOrCreate()) };
  });
  expect(first.key).toHaveLength(32);

  await page.reload();
  const second = await page.evaluate(async () => {
    const m = await import(/* @vite-ignore */ '/src/platform/' + 'index.ts');
    const p = await m.openPlatform({ phone: false });
    const blob = await p.blobs.read('b', 'h');
    return {
      doc: Array.from(p.files.get('doc') ?? []),
      has: p.host.blobHas('b', 'h'),
      size: blob?.size,
      key: Array.from(await p.keys.loadOrCreate()),
    };
  });
  expect(second.doc).toEqual([4, 5, 6]);
  expect(second.has).toBe(true);
  expect(second.size).toBe(1000);
  expect(second.key).toEqual(first.key);
});

test('a blobPut survives a reload and reads back by range', async ({ page }) => {
  await page.goto('/');
  await page.evaluate(async () => {
    const m = await import(/* @vite-ignore */ '/src/platform/' + 'index.ts');
    const p = await m.openPlatform({ phone: false });
    await p.blobs.put('pb', 'ph', new Uint8Array(600 * 1024).fill(9));
  });
  await page.reload();
  const r = await page.evaluate(async () => {
    const m = await import(/* @vite-ignore */ '/src/platform/' + 'index.ts');
    const p = await m.openPlatform({ phone: false });
    const part = await p.host.blobRead('pb', 'ph', 256 * 1024, 256 * 1024);
    return { has: p.host.blobHas('pb', 'ph'), len: part?.length, first: part?.[0] };
  });
  expect(r).toEqual({ has: true, len: 256 * 1024, first: 9 });
});

test('an unsent upload stays pinned through a reload while a replicated original makes room', async ({ page }) => {
  await page.goto('/');
  await page.evaluate(async () => {
    const m = await import(/* @vite-ignore */ '/src/platform/' + 'index.ts');
    const p = await m.openPlatform({ phone: false, policy: { budgetBytes: 2500 } });
    await p.blobs.put('A', 'unsent', new Uint8Array(1000).fill(1));
    await p.blobs.setPinned('A', ['unsent']);
    await p.blobs.setPinned('B', []); // board switch
    const s = p.host.blobOpen('B', 'synced', 1000);
    p.host.blobWrite(s, new Uint8Array(1000).fill(2));
    await p.blobs.close(s, true);
  });
  await page.reload();
  const r = await page.evaluate(async () => {
    const m = await import(/* @vite-ignore */ '/src/platform/' + 'index.ts');
    const p = await m.openPlatform({ phone: false, policy: { budgetBytes: 2500 } });
    await p.blobs.put('B', 'new', new Uint8Array(1000).fill(3)); // over budget: one original must go
    const blob = await p.blobs.readOriginal('A', 'unsent');
    return { pinned: p.blobs.isPinned('A', 'unsent'), unsent: blob.size, synced: p.host.blobHas('B', 'synced'), fresh: p.host.blobHas('B', 'new') };
  });
  expect(r).toEqual({ pinned: true, unsent: 1000, synced: false, fresh: true });
});
