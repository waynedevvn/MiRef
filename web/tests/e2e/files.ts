// Test files for the E19 editing suite: PNGs made on the fly (each one different, so each has its own blob), a file
// with a HEIC header, and an independent BLAKE3 (the hash the board uses for blobs) to check what the host stored.
import { deflateSync } from 'node:zlib';

// ---------------------------------------------------------------- BLAKE3 (reference algorithm, hash mode, 32 bytes)

const IV = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
const PERM = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
const CHUNK_START = 1, CHUNK_END = 2, PARENT = 4, ROOT = 8;
const CHUNK = 1024, BLOCK = 64;

const rotr = (x: number, n: number) => ((x >>> n) | (x << (32 - n))) >>> 0;

function g(s: Uint32Array, a: number, b: number, c: number, d: number, x: number, y: number): void {
  s[a] = s[a] + s[b] + x; s[d] = rotr(s[d] ^ s[a], 16); s[c] = s[c] + s[d]; s[b] = rotr(s[b] ^ s[c], 12);
  s[a] = s[a] + s[b] + y; s[d] = rotr(s[d] ^ s[a], 8); s[c] = s[c] + s[d]; s[b] = rotr(s[b] ^ s[c], 7);
}

function compress(cv: ArrayLike<number>, m: Uint32Array, counter: number, len: number, flags: number): Uint32Array {
  const s = new Uint32Array([...Array.from(cv), IV[0], IV[1], IV[2], IV[3],
    counter >>> 0, Math.floor(counter / 0x100000000), len, flags]);
  let w = m;
  for (let r = 0; r < 7; r++) {
    g(s, 0, 4, 8, 12, w[0], w[1]); g(s, 1, 5, 9, 13, w[2], w[3]); g(s, 2, 6, 10, 14, w[4], w[5]); g(s, 3, 7, 11, 15, w[6], w[7]);
    g(s, 0, 5, 10, 15, w[8], w[9]); g(s, 1, 6, 11, 12, w[10], w[11]); g(s, 2, 7, 8, 13, w[12], w[13]); g(s, 3, 4, 9, 14, w[14], w[15]);
    w = Uint32Array.from(PERM, (i) => w[i]);
  }
  for (let i = 0; i < 8; i++) { s[i] ^= s[i + 8]; s[i + 8] ^= cv[i]; }
  return s;
}

function words(bytes: Uint8Array, at: number, len: number): Uint32Array {
  const block = new Uint8Array(BLOCK);
  block.set(bytes.subarray(at, at + len));
  const dv = new DataView(block.buffer);
  return Uint32Array.from({ length: 16 }, (_, i) => dv.getUint32(i * 4, true));
}

function chunkCv(data: Uint8Array, index: number, root: boolean): Uint32Array {
  const start = index * CHUNK;
  const len = Math.max(0, Math.min(CHUNK, data.length - start));
  const blocks = Math.max(1, Math.ceil(len / BLOCK));
  let cv: ArrayLike<number> = IV;
  for (let b = 0; b < blocks; b++) {
    const blen = Math.min(BLOCK, len - b * BLOCK);
    let flags = (b === 0 ? CHUNK_START : 0) | (b === blocks - 1 ? CHUNK_END : 0);
    if (root && b === blocks - 1) flags |= ROOT;
    cv = compress(cv, words(data, start + b * BLOCK, blen), index, blen, flags).subarray(0, 8);
  }
  return cv as Uint32Array;
}

function subtree(data: Uint8Array, first: number, count: number, root: boolean): Uint32Array {
  if (count === 1) return chunkCv(data, first, root);
  let left = 1;
  while (left * 2 < count) left *= 2;
  const m = new Uint32Array(16);
  m.set(subtree(data, first, left, false), 0);
  m.set(subtree(data, first + left, count - left, false), 8);
  return compress(IV, m, 0, BLOCK, PARENT | (root ? ROOT : 0)).subarray(0, 8);
}

/** BLAKE3 of `data` as 64 lowercase hex characters. */
export function blake3Hex(data: Uint8Array): string {
  const cv = subtree(data, 0, Math.max(1, Math.ceil(data.length / CHUNK)), true);
  const out = Buffer.alloc(32);
  for (let i = 0; i < 8; i++) out.writeUInt32LE(cv[i], i * 4);
  return out.toString('hex');
}

// ---------------------------------------------------------------- PNG

const CRC = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});

function crc32(buf: Uint8Array): number {
  let c = 0xffffffff;
  for (const b of buf) c = CRC[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type: string, data: Uint8Array): Buffer {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length, 0);
  head.write(type, 4, 'ascii');
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])), 0);
  return Buffer.concat([head, data, crc]);
}

let seed = (Date.now() ^ (process.pid << 8)) >>> 0;
function rand(): number {
  seed = (seed * 1664525 + 1013904223) >>> 0;
  return seed;
}

/**
 * An RGB PNG of `w`×`h` with a random gradient (so every call gives a new blob). `noise` fills every pixel with
 * random bytes, which makes the file about `w*h*3` bytes (for upload-time checks).
 */
export function makePng(w = 320, h = 200, noise = false, note = true): Buffer {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; ihdr[9] = 2; // 8-bit RGB
  const [r0, g0, b0] = [rand() & 255, rand() & 255, rand() & 255];
  const raw = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++) {
    const row = y * (w * 3 + 1);
    for (let x = 0; x < w; x++) {
      const p = row + 1 + x * 3;
      if (noise) { const v = rand(); raw[p] = v; raw[p + 1] = v >>> 8; raw[p + 2] = v >>> 16; continue; }
      raw[p] = (r0 + x) & 255; raw[p + 1] = (g0 + y) & 255; raw[p + 2] = (b0 + x + y) & 255;
    }
  }
  const sig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  // A PNG with a chunk nobody knows stays the file it is; without one the page keeps it as a lighter Kyomi file.
  return Buffer.concat([sig, chunk('IHDR', ihdr), ...(note ? [chunk('miTt', Buffer.from('test'))] : []),
    chunk('IDAT', deflateSync(raw, { level: noise ? 0 : 6 })), chunk('IEND', new Uint8Array())]);
}

/**
 * A minimal HEIF still (brand `heic`): `ftyp`, then `meta` with `pitm` → item 1 → `ispe` w×h + `irot` (quarter turns).
 * No coded image, so Chromium cannot draw it: the core keeps it as the original at its upright size.
 */
export function makeHeic(w = 120, h = 80, irot = 1): Buffer {
  const bx = (kind: string, body: Buffer): Buffer => {
    const head = Buffer.alloc(8);
    head.writeUInt32BE(body.length + 8, 0);
    head.write(kind, 4, 'ascii');
    return Buffer.concat([head, body]);
  };
  const u32 = (n: number) => { const b = Buffer.alloc(4); b.writeUInt32BE(n, 0); return b; };
  const ftyp = bx('ftyp', Buffer.concat([Buffer.from('heic', 'ascii'), u32(0), Buffer.from('mif1', 'ascii')]));
  const ispe = bx('ispe', Buffer.concat([u32(0), u32(w), u32(h)]));
  const ipco = bx('ipco', Buffer.concat([ispe, bx('irot', Buffer.from([irot]))]));
  const ipma = bx('ipma', Buffer.from([0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2, 0x81, 0x82]));
  const pitm = bx('pitm', Buffer.from([0, 0, 0, 0, 0, 1]));
  const meta = bx('meta', Buffer.concat([u32(0), pitm, bx('iprp', Buffer.concat([ipco, ipma]))]));
  return Buffer.concat([ftyp, meta]);
}
