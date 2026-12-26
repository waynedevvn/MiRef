import { expect, test } from '@playwright/test';

const HARNESS = '/tests/media/harness.html';

test.beforeEach(async ({ page }) => {
  await page.goto(HARNESS);
  await page.evaluate(async () => {
    await window.__mediaHarness!.ready;
    window.__mediaHarness!.reset();
  });
});

test('EXIF rotate-90 JPEG fixture decodes upright portrait (80x120) matching desktop and core header', async ({ page }) => {
  const result = await page.evaluate(() =>
    window.__mediaHarness!.checkOrientationFixture('/tests/fixtures/media/exif-rotate-90.jpg'),
  );
  // Core sniff_mime_and_dims (E4) and step-1 imageSize both swap raw 120x80 -> 80x120.
  expect(result.headerDims).toEqual([80, 120]);
  // Browser decode (createImageBitmap) rotates pixels 90 CW -> 80x120 portrait matching desktop ref-canvas.
  expect(result.bitmapW).toBe(80);
  expect(result.bitmapH).toBe(120);
  // Raw top half was red, bottom half blue -> after Rotate 90 CW: left is blue, right is red.
  expect(result.leftPixel[2]).toBeGreaterThan(200);
  expect(result.leftPixel[0]).toBeLessThan(60);
  expect(result.rightPixel[0]).toBeGreaterThan(200);
  expect(result.rightPixel[2]).toBeLessThan(60);
});

test('synthetic DataTransfer drop of two PNGs gives two primeMedia calls before one drop call with two files', async ({ page }) => {
  const summary = await page.evaluate(async () => {
    const h = window.__mediaHarness!;
    const f1 = await h.makePngFile('one.png', 32, 24, '#e74c3c');
    const f2 = await h.makePngFile('two.png', 48, 36, '#3498db');
    h.dispatchDropFiles([f1, f2], 240, 180);

    // Wait for the batched drop call to arrive from the real media worker.
    const deadline = performance.now() + 10000;
    while (!h.app.records.some((r) => r.method === 'drop')) {
      if (performance.now() > deadline) throw new Error('timed out waiting for drop');
      await new Promise((r) => setTimeout(r, 15));
    }

    const methods = h.app.records.map((r) => r.method);
    const dropIdx = methods.indexOf('drop');
    const primeRecords = h.app.records
      .map((r, i) => ({ r, i }))
      .filter(({ r }) => r.method === 'primeMedia');
    const dropPayload = h.app.records[dropIdx].args[0] as {
      files: { name: string; bytes: Uint8Array; prepared?: { mime: string; width: number; height: number; size: number } }[];
      fromPaste: boolean;
      at: { x: number; y: number } | null;
    };
    const storedInBlobStore = primeRecords.map(({ r }) => h.blobs.has(h.boardId, String(r.args[0])));

    return {
      dragFiles: h.app.records.filter((r) => r.method === 'dragFiles').map((r) => r.args[0]),
      dropCount: methods.filter((m) => m === 'drop').length,
      primeCount: primeRecords.length,
      allPrimesBeforeDrop: primeRecords.every(({ i }) => i < dropIdx),
      fileNames: dropPayload.files.map((f) => f.name),
      fileSizes: dropPayload.files.map((f) => f.bytes.byteLength),
      prepared: dropPayload.files.map((f) => f.prepared && [f.prepared.mime, f.prepared.width, f.prepared.height, f.prepared.size > 50]),
      fromPaste: dropPayload.fromPaste,
      at: dropPayload.at,
      storedInBlobStore,
    };
  });

  expect(summary.dragFiles).toEqual([true, false]);
  expect(summary.dropCount).toBe(1);
  expect(summary.primeCount).toBe(2);
  expect(summary.allPrimesBeforeDrop).toBe(true);
  expect(summary.fileNames).toEqual(['one.png', 'two.png']);
  // Stored by the real worker: the core gets metadata only, never the bytes to copy into wasm.
  expect(summary.fileSizes).toEqual([0, 0]);
  expect(summary.prepared).toEqual([['image/png', 32, 24, true], ['image/png', 48, 36, true]]);
  expect(summary.fromPaste).toBe(false);
  expect(summary.at).toEqual({ x: 240, y: 180 });
  expect(summary.storedInBlobStore).toEqual([true, true]);
});

test('an SVG output is rasterized on the main thread and edited to PNG by the edit-only worker', async ({ page }) => {
  const out = await page.evaluate(() =>
    window.__mediaHarness!.svgOutputPng(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20"><rect width="20" height="20" fill="#f00"/><rect x="20" width="20" height="20" fill="#00f"/></svg>',
    ),
  );
  expect(out.type).toBe('image/png');
  expect([out.width, out.height]).toEqual([40, 20]);
  expect(out.left[0]).toBeGreaterThan(200);
  expect(out.right[2]).toBeGreaterThan(200);
});

test('paste of an image gives drop with fromPaste: true (and ignores paste inside text sink)', async ({ page }) => {
  const result = await page.evaluate(async () => {
    const h = window.__mediaHarness!;
    const img = await h.makePngFile('clip.png', 20, 20, '#2ecc71');
    const other = await h.makePngFile('sink.png', 20, 20, '#e74c3c');

    // Paste inside the text sink must be ignored by media-in. media-in takes a paste synchronously (preventDefault
    // before any await), so the dispatch itself tells whether it was taken; the window paste below proves the signal.
    const sink = document.getElementById('text-sink') as HTMLTextAreaElement;
    sink.focus();
    const sinkTaken = h.dispatchPasteFile(other, sink);

    // Blur the text sink and paste on window.
    sink.blur();
    const windowTaken = h.dispatchPasteFile(img, window);
    const deadline = performance.now() + 10000;
    while (!h.app.records.some((r) => r.method === 'drop')) {
      if (performance.now() > deadline) throw new Error('timed out waiting for paste drop');
      await new Promise((r) => setTimeout(r, 15));
    }
    const dropPayload = h.app.records.find((r) => r.method === 'drop')!.args[0] as {
      files: { name: string; bytes: Uint8Array }[];
      fromPaste: boolean;
    };
    return {
      sinkTaken,
      windowTaken,
      fromPaste: dropPayload.fromPaste,
      fileNames: dropPayload.files.map((f) => f.name),
      primeCount: h.app.records.filter((r) => r.method === 'primeMedia').length,
    };
  });

  expect(result.sinkTaken).toBe(false);
  expect(result.windowTaken).toBe(true);
  expect(result.fromPaste).toBe(true);
  expect(result.fileNames).toEqual(['clip.png']);
  expect(result.primeCount).toBe(1);
});

test('file input is clicked inside the same task as the ui call that requested pickFile', async ({ page }) => {
  const res = await page.evaluate(() => {
    const h = window.__mediaHarness!;
    h.pushEffects([{ kind: 'pickFile', purpose: 'add-media', extensions: ['png', 'jpg', 'webp'], multiple: true }]);
    const desktop = h.callUiAndCheckPickerSync('dock', 'dock:import', null);

    h.reconfigureTouch(true);
    h.pushEffects([{ kind: 'pickFile', purpose: 'add-media', extensions: ['png', 'jpg'], multiple: true }]);
    const touch = h.callUiAndCheckPickerSync('dock', 'dock:import', null);
    return { desktop, touch };
  });

  expect(res.desktop).toEqual({ clickedDuringUi: true, accept: '.png,.jpg,.webp', multiple: true });
  expect(res.touch).toEqual({ clickedDuringUi: true, accept: 'image/*,video/*', multiple: true });
});

test('main thread is never blocked over 50 ms while a 12 MP JPEG is prepared in the media worker', { tag: '@perf' }, async ({
  page,
  browserName,
}) => {
  test.skip(browserName !== 'chromium', 'longtask PerformanceObserver check is Chromium-specific per E15');

  const result = await page.evaluate(async () => {
    const h = window.__mediaHarness!;
    // Generate a real 12 MP (4000x3000) JPEG BEFORE starting the long-task observer.
    const bigJpeg = await h.makeLargeJpegFile('photo-12mp.jpg', 4000, 3000);
    // Named wait (@perf): let the JPEG encode's trailing tasks end so they are not counted as the drop's long tasks.
    await new Promise((r) => setTimeout(r, 100));

    const longTasks: number[] = [];
    const obs = new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        longTasks.push(entry.duration);
      }
    });
    obs.observe({ type: 'longtask' });

    const t0 = performance.now();
    h.dispatchDropFiles([bigJpeg], 300, 200);

    const deadline = performance.now() + 20000;
    while (!h.app.records.some((r) => r.method === 'drop')) {
      if (performance.now() > deadline) throw new Error('timed out waiting for 12 MP JPEG drop');
      await new Promise((r) => setTimeout(r, 10));
    }
    const elapsedMs = performance.now() - t0;
    // Entries the observer has queued but not delivered yet.
    for (const entry of obs.takeRecords()) longTasks.push(entry.duration);
    obs.disconnect();

    const prime = h.app.records.find((r) => r.method === 'primeMedia');
    const drop = h.app.records.find((r) => r.method === 'drop')!.args[0] as {
      files: { name: string; bytes: Uint8Array; prepared?: { size: number } }[];
    };
    const hash = prime ? String(prime.args[0]) : '';
    const dhash = prime ? prime.args[1] : null;

    return {
      jpegBytes: bigJpeg.size,
      droppedBytes: drop.files[0]?.bytes.byteLength ?? 0,
      preparedSize: drop.files[0]?.prepared?.size,
      hashLen: hash.length,
      hasDhash: typeof dhash === 'bigint',
      storedInBlobStore: h.blobs.has(h.boardId, hash),
      longTasks,
      maxLongTaskMs: longTasks.length ? Math.max(...longTasks) : 0,
      elapsedMs,
    };
  });

  expect(result.jpegBytes).toBeGreaterThan(100_000);
  // Stored in the BlobStore: the core gets metadata only, never the bytes.
  expect(result.droppedBytes).toBe(0);
  expect(result.preparedSize).toBe(result.jpegBytes);
  expect(result.hashLen).toBe(64);
  expect(result.hasDhash).toBe(true);
  expect(result.storedInBlobStore).toBe(true);
  // E15 acceptance: no main-thread long task > 50 ms while preparing a 12 MP JPEG.
  expect(result.maxLongTaskMs).toBeLessThanOrEqual(50);
});

test('a PNG is kept as a Kyomi file and comes back with every pixel', async ({ page }) => {
  const got = await page.evaluate(async () => {
    const { drawable, isKyomi, packPng, portable } = await import('/src/canvas/kyomi.ts' as string) as typeof import('../../src/canvas/kyomi');
    const { decode } = await import('/src/canvas/decode.worker.ts' as string) as typeof import('../../src/canvas/decode.worker');
    const read = async (source: Blob | ImageData) => {
      const picture = await createImageBitmap(source);
      const ctx = new OffscreenCanvas(picture.width, picture.height).getContext('2d')!;
      ctx.drawImage(picture, 0, 0);
      return ctx.getImageData(0, 0, picture.width, picture.height).data;
    };
    const out = [];
    let seed = 7;
    for (const alpha of [255, 120]) {
      const image = new ImageData(400, 300);
      for (let i = 0; i < image.data.length; i += 4) {
        const x = (i / 4) % 400, y = Math.floor(i / 1600);
        const grain = (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) >>> 29;
        image.data.set([x / 2 + grain, y / 2 + grain, 90 + grain, alpha], i);
      }
      const canvas = new OffscreenCanvas(400, 300);
      canvas.getContext('2d')!.putImageData(image, 0, 0);
      const png = await canvas.convertToBlob({ type: 'image/png' });
      const file = await packPng(new Uint8Array(await png.arrayBuffer()));
      if (!file) { out.push({ made: false }); continue; }
      const kept = new Blob([file as BlobPart]);
      const [want, drawn, back] = [await read(png), await read(await drawable(kept)), await portable(kept)];
      const left = await read(back);
      const small = await decode({ id: 0, blob: kept, side: 100, aspect: 1, nearest: false, gray: false, encode: false });
      out.push({
        made: isKyomi(file), smaller: file.length < png.size * 0.92, drawn: want.every((v, i) => v === drawn[i]),
        left: back.type === 'image/png' && want.every((v, i) => v === left[i]), small: [small.bitmap!.width, small.bitmap!.height], native: small.native,
      });
    }
    return out;
  });
  const fine = { made: true, smaller: true, drawn: true, left: true, small: [100, 75], native: [400, 300] };
  expect(got).toEqual([fine, fine]);
});
