//! kyomi: a lossless picture format. Smaller than PNG and lossless WebP, quick to open, plain safe Rust.
//!
//! ```
//! let pixels = [200, 30, 30, 255].repeat(64 * 48); // RGBA, row by row
//! let file = kyomi::encode(&pixels, 64, 48, &kyomi::Extras::default()).unwrap();
//! let picture = kyomi::decode(&file, 50_000_000).unwrap();
//! assert_eq!((picture.width, picture.height, picture.rgba), (64, 48, pixels));
//! ```
//!
//! Files from strangers are fine: `decode` never panics, checks every size before it allocates and finds accidental
//! damage with a checksum. It does not find tampering; sign or encrypt files where that matters.
//! The layout of a file is in FORMAT.md.
#![forbid(unsafe_code)]

mod codec {
//! The pixels of a picture: ONE Huffman symbol per pixel, a predictor per 8x8 tile, matches.
//!
//! A pixel is predicted from its neighbours in the planes R-G, G, B-G, A. Each colour residual falls into one of 13
//! classes, and the three classes of a pixel are coded as one joint symbol: one table lookup per pixel. The same alphabet
//! holds runs (repeat the left or the upper pixels), matches (copy from further back) and two escapes. The residual
//! activity around a pixel picks the code table. The encoder picks the predictor of a tile by the real price of its codes.
//!
//! Layout: length of the code tables | code tables | for each band: length, bits. The bands (about
//! 512 Kpx) share the tables and nothing else: they can be decoded in any order or in parallel.
//!
//! Ideas from LOCO-I (median predictor), WebP lossless (subtract green, predictor tiles), LZ77 and deflate (matches,
//! canonical codes), F. Giesen's notes on bit readers. All code is our own.

pub type Pixel = [u8; 4];

const TILE: usize = 8;
const BAND: usize = 1 << 19; // pixels
const EXACT: usize = 3; // residuals -3..=3 are classes of their own, larger ones share classes and have raw bits
const CLASSES: usize = 2 * EXACT + 1 + 6;
// Symbols of the pixel tables: class of G * 169 + class of R-G * 13 + class of B-G, then:
const PIXELS: usize = CLASSES * CLASSES * CLASSES;
const LENGTHS: usize = 32; // length classes of runs and matches
const LEFT: usize = PIXELS; // run of the left pixel
const UP: usize = LEFT + LENGTHS; // run of the pixels above
const AGAIN: usize = UP + LENGTHS; // match at the distance of the last match
const MATCH: usize = AGAIN + LENGTHS; // match, its distance follows
const ESCAPE: usize = MATCH + LENGTHS; // rare pixel, its three classes follow
const ALPHA: usize = ESCAPE + 1; // a residual of alpha follows, then the pixel
const SYMBOLS: usize = ALPHA + 1;
const BITS: u32 = 11; // longest code of a pixel table
const CONTEXTS: usize = 32; // pixel tables; `context` uses 18 of them
const AFTER_ALPHA: usize = 8; // the table after a pixel whose alpha was not as predicted
// Small tables: codes of at most 8 bits.
const T_ALPHA: usize = 0; // 2 tables, residual of alpha: after a pixel without one, after a pixel with one
const T_MODE: usize = 2; // 2 tables, predictor of a tile: the tiles to the left and above have the same, or not
const T_DISTANCE: usize = 4;
const T_CLASS: usize = 5; // 3 tables, the classes of a rare pixel
const SMALL: usize = 8;
const SMALL_SYMBOLS: usize = 64;
// Border cells of a row. The decoder may write 7 cells more than a run is long.
const PAD_L: usize = 8;
const PAD_R: usize = 12;
const MAX_RUN: usize = 1 << 16;
pub const MAX_PIXELS: usize = 1 << 28; // of any picture: keeps all sizes far from the limits of 32 bits

// ---------------------------------------------------------------- pixels and predictors

/// A pixel in the form it is predicted in: [R-G+128, G, B-G+128, A].
type Cell = [u8; 4];
const BLACK: Cell = [128, 0, 128, 255];

#[inline(always)]
fn to_cell([r, g, b, a]: Pixel) -> Cell { [r.wrapping_sub(g).wrapping_add(128), g, b.wrapping_sub(g).wrapping_add(128), a] }
#[inline(always)]
fn from_cell(c: Cell) -> Pixel {
    let x = u32::from_le_bytes(c);
    let g = x >> 8 & 255;
    let rb = (x & 0x00FF_00FF).wrapping_add(g | g << 16).wrapping_add(0x0080_0080) & 0x00FF_00FF;
    (rb | x & 0xFF00_FF00).to_le_bytes()
}
/// Reads the lanes one by one: LLVM makes a vector of that, a copy of the whole cell would become one integer.
#[inline(always)]
fn lanes(c: &Cell) -> [i32; 4] { [c[0] as i32, c[1] as i32, c[2] as i32, c[3] as i32] }

const MODES: usize = 22;
const SAME_LEFT: usize = MODES; // more mode symbols: the predictor of the tile to the left, or of the tile above
const SAME_UP: usize = MODES + 1;

/// The predictors for four i32 lanes (a pixel) and for i16 lanes (a row of a tile, in the encoder).
macro_rules! predictors {
    ($name:ident, $t:ty) => {
        #[inline(always)]
        #[allow(clippy::too_many_arguments)]
        fn $name<const N: usize>(
            mode: u8, w: &[$t; N], n: &[$t; N], nw: &[$t; N], ne: &[$t; N], ww: &[$t; N],
            nn: impl Fn() -> [$t; N], nee: impl Fn() -> [$t; N],
        ) -> [$t; N] {
            macro_rules! each { ($i:ident => $e:expr) => { std::array::from_fn::<$t, N, _>(|$i| $e) } }
            // limited to the range of the left, upper and upper right pixel
            let near = |v: [$t; N]| each!(i => v[i].max(w[i].min(n[i]).min(ne[i])).min(w[i].max(n[i]).max(ne[i])));
            match mode {
                0 => near(each!(i => w[i] + n[i] - nw[i])),
                1 => { let nn = nn(); near(each!(i => 2 * n[i] - nn[i])) }
                2 => near(each!(i => 2 * w[i] - ww[i])),
                3 => { let nn = nn(); near(each!(i => (w[i] + n[i] + ne[i] - nn[i] + 1) >> 1)) }
                4 => *nw,
                5 => each!(i => w[i] + n[i] - nw[i]),
                6 => nn(),
                7 => *ne,
                8 => near(each!(i => w[i] + ne[i] - n[i])),
                9 => each!(i => 2 * w[i] - ww[i]),
                10 => nee(),
                11 => { let nn = nn(); near(each!(i => (3 * (w[i] + n[i]) - ww[i] - nn[i] + 2) >> 2)) }
                12 => { let nn = nn(); near(each!(i => (4 * w[i] + 2 * ne[i] - ww[i] - nn[i] + 2) >> 2)) }
                13 => each!(i => (8 * w[i] + 3 * (ne[i] - nw[i]) + 4) >> 3),
                14 => { let nn = nn(); near(each!(i => (5 * (w[i] + n[i]) - 3 * nw[i] + 2 * ne[i] - nn[i] + 4) >> 3)) }
                15 => each!(i => (2 * w[i] + n[i] + ne[i] + 2) >> 2),
                16 => near(each!(i => (w[i] + 2 * n[i] - nw[i] + 1) >> 1)),
                17 => near(each!(i => (2 * w[i] + n[i] - nw[i] + 1) >> 1)),
                18 => each!(i => (w[i] + n[i] - nw[i]).max(w[i].min(n[i])).min(w[i].max(n[i]))),
                19 => each!(i => (w[i] + nw[i] + 1) >> 1),
                20 => each!(i => (n[i] + nw[i] + 1) >> 1),
                _ => { let nn = nn(); each!(i => 2 * n[i] - nn[i]) }
            }
        }
    };
}
predictors!(predict, i32);
predictors!(predict_row, i16);

// ---------------------------------------------------------------- symbols and contexts

/// Class of a residual -> (its value if exact, else its smallest magnitude; number of raw bits; typical magnitude).
/// The raw bits of a large residual: the lowest is the sign, the others are added to the smallest magnitude.
const fn class(k: usize) -> (i32, u32, i32) {
    let m = (k as i32 + 1) / 2;
    if k <= 2 * EXACT { return (if k & 1 == 1 { m } else { -m }, 0, m) }
    let size = 2 << (k - 2 * EXACT - 1);
    let first = EXACT as i32 - 1 + size;
    (first, size.ilog2() + 1, first + size / 2)
}
/// Classes of G, R-G and B-G of a pixel symbol.
const fn classes(symbol: usize) -> [usize; 3] { [symbol / (CLASSES * CLASSES), symbol / CLASSES % CLASSES, symbol % CLASSES] }
fn raw_bits(symbol: usize) -> u32 { if symbol < PIXELS { classes(symbol).iter().map(|&k| class(k).1).sum() } else { 0 } }

// The activity of a pixel is two lanes of 5 bits: |chroma| - |luma| + 15 from bit 7 and |chroma| + |luma| from bit 15.
// That is their place in the entries of the pixel tables, and it doubles them (weight 2 of 8 in a context).
const CALM: u32 = 15 << 7;
const ACTIVITY: u32 = 31 << 7 | 31 << 15;
const fn activity(symbol: usize) -> u32 {
    if symbol >= PIXELS { return CALM }
    let [g, r, b] = classes(symbol);
    let (luma, chroma) = (class(g).2, class(r).2 + class(b).2);
    let (more, sum) = (chroma - luma + 15, chroma + luma);
    (if more > 30 { 30 } else if more < 0 { 0 } else { more as u32 }) << 7 | (if sum > 31 { 31 } else { sum as u32 }) << 15
}
/// The pixel table: the octave of the activity around the pixel, and whether that is chroma more than luma.
#[inline(always)]
fn context(w: u32, others: u32) -> usize {
    let sum = w + others;
    ((sum.leading_zeros() & 15) << 1 | (sum >> 13 & 1)) as usize
}
/// The part of a context that does not need the left pixel.
#[inline(always)]
fn others(n: u32, ne: u32, ww: u32, nw: u32) -> u32 { n + ne + ((nw + ww) >> 1) }

/// Lengths and distances, two classes per octave: value -> (class, raw bits, their number).
#[inline(always)]
fn length_class(v: u32) -> (usize, u32, u32) {
    if v < 4 { return (v as usize, 0, 0) }
    let n = v.ilog2() - 1;
    ((2 * n + (v >> n)) as usize, v & ((1 << n) - 1), n)
}
/// class -> (smallest value, number of raw bits)
#[inline(always)]
fn length_base(k: u32) -> (u32, u32) {
    if k < 4 { return (k, 0) }
    let n = k / 2 - 1;
    ((2 + (k & 1)) << n, n)
}

// ---------------------------------------------------------------- bits and canonical Huffman codes

/// Bit writer into `out`, which must have room: see `reserve`.
struct Writer { out: Vec<u8>, at: usize, buf: u64, n: u32 }
impl Writer {
    fn new(out: Vec<u8>) -> Self { Writer { at: out.len(), out, buf: 0, n: 0 } }
    /// Room for that many calls of `put`.
    fn reserve(&mut self, puts: usize) { self.out.resize(self.at + 4 * puts + 8, 0) }
    #[inline(always)]
    fn put(&mut self, v: u32, bits: u32) {
        self.buf |= (v as u64) << self.n;
        self.n += bits;
        self.out[self.at..self.at + 4].copy_from_slice(&(self.buf as u32).to_le_bytes());
        let full = self.n >> 5;
        self.at += 4 * full as usize;
        self.buf >>= 32 * full;
        self.n &= 31;
    }
    /// A code with its length << 16.
    #[inline(always)]
    fn code(&mut self, code: u32) { self.put(code & 0xFFFF, code >> 16) }
    /// Elias gamma code.
    fn number(&mut self, v: u32) {
        let l = (v + 1).ilog2();
        self.put((1 << l) - 1, l + 1);
        self.put(v + 1 - (1 << l), l);
    }
    fn finish(mut self) -> Vec<u8> {
        self.reserve(0);
        self.out[self.at..self.at + 4].copy_from_slice(&(self.buf as u32).to_le_bytes());
        self.out.truncate(self.at + self.n.div_ceil(8) as usize);
        self.out
    }
}

/// Bit reader. Past the end it delivers zeros and counts them in `over`.
struct Reader<'a> { rest: &'a [u8], buf: u64, n: u32, over: u64 }
impl<'a> Reader<'a> {
    fn new(rest: &'a [u8]) -> Self { Reader { rest, buf: 0, n: 0, over: 0 } }
    /// Afterwards at least 56 bits are in `buf`.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(c) = self.rest.first_chunk::<8>() {
            self.buf |= u64::from_le_bytes(*c) << (self.n & 63);
            self.rest = &self.rest[(63 - (self.n & 63)) as usize >> 3..];
            self.n |= 56;
        } else {
            // by value: a reader whose address is taken could not live in registers
            (self.rest, self.buf, self.n, self.over) = Self::fill_slowly(self.rest, self.buf, self.n, self.over);
        }
    }
    #[cold]
    #[inline(never)]
    fn fill_slowly(mut rest: &[u8], mut buf: u64, mut n: u32, mut over: u64) -> (&[u8], u64, u32, u64) {
        while n < 56 {
            match rest.split_first() {
                Some((&byte, more)) => (rest, buf) = (more, buf | (byte as u64) << n),
                None => over += 8,
            }
            n += 8;
        }
        (rest, buf, n, over)
    }
    #[inline(always)]
    fn take(&mut self, bits: u32) -> u32 {
        let v = (self.buf & ((1 << bits) - 1)) as u32;
        self.buf >>= bits;
        self.n -= bits;
        v
    }
    /// A symbol of a small table.
    #[inline(always)]
    fn small(&mut self, table: &[u32; 256]) -> usize {
        let e = table[(self.buf & 255) as usize];
        self.take(e & 63);
        (e >> 20) as usize
    }
    fn number(&mut self) -> u32 {
        self.fill();
        let l = (!self.buf).trailing_zeros().min(20);
        self.take(l + 1);
        (1 << l) + self.take(l) - 1
    }
    /// Everything was read up to the unused bits of the last byte, and nothing beyond.
    fn at_end(&self) -> bool {
        let unread = 8 * self.rest.len() as u64 + self.n as u64;
        (self.over..self.over + 8).contains(&unread)
    }
}

/// Code lengths of at most `limit` bits for the symbols that occur (at most 2^limit of them).
fn code_lengths(counts: &[u32], limit: u32) -> Vec<u8> {
    let mut len = vec![0u8; counts.len()];
    let mut symbols: Vec<usize> = (0..counts.len()).filter(|&s| counts[s] > 0).collect();
    let n = symbols.len();
    if n < 2 {
        symbols.iter().for_each(|&s| len[s] = 1);
        return len;
    }
    symbols.sort_by_key(|&s| counts[s]);
    // two queues: the leaves 0..n by weight, and the inner nodes from n on in the order they are made
    let mut weight: Vec<u64> = symbols.iter().map(|&s| counts[s] as u64).collect();
    let mut parent = vec![0; 2 * n];
    let (mut a, mut b) = (0, n);
    for k in n..2 * n - 1 {
        let mut sum = 0;
        for _ in 0..2 {
            let next = if a < n && (b >= k || weight[a] <= weight[b]) { &mut a } else { &mut b };
            sum += weight[*next];
            parent[*next] = k;
            *next += 1;
        }
        weight.push(sum);
    }
    let mut depth = vec![0u32; 2 * n];
    let mut number = [0u32; 17]; // of codes by length
    for i in (0..2 * n - 2).rev() {
        depth[i] = depth[parent[i]] + 1;
        if i < n { number[depth[i].min(limit) as usize] += 1 }
    }
    // cutting the long codes may have taken too much of the code space: lengthen shorter ones
    let mut used: u32 = (1..=limit).map(|l| number[l as usize] << (limit - l)).sum();
    while used > 1 << limit {
        let l = (1..limit as usize).rev().find(|&l| number[l] > 0).unwrap();
        number[l] -= 1;
        number[l + 1] += 2;
        number[limit as usize] -= 1;
        used -= 1;
    }
    let mut lengths = (1..=limit as u8).flat_map(|l| std::iter::repeat_n(l, number[l as usize] as usize));
    symbols.iter().rev().for_each(|&s| len[s] = lengths.next().unwrap());
    len
}
/// Calls `f(symbol, length, code)` with the canonical codes, lowest bit first. None if there are too many codes.
fn for_codes(len: &[u8], limit: u32, mut f: impl FnMut(usize, u32, u32)) -> Option<()> {
    let mut next = [0u32; 17];
    for &l in len.iter().filter(|&&l| l > 0) { next[l as usize + 1] += 1 }
    for l in 1..=limit as usize { next[l] = (next[l] + next[l - 1]) << 1 }
    if next[limit as usize] + next[limit as usize + 1] > 1 << limit { return None }
    for (s, &l) in len.iter().enumerate().filter(|x| *x.1 > 0) {
        f(s, l as u32, next[l as usize].reverse_bits() >> (32 - l as u32));
        next[l as usize] += 1;
    }
    Some(())
}

// ---------------------------------------------------------------- code tables in the file

/// The order in which the code lengths of pixel tables are stored: likely symbols first.
static ORDER: [u16; SYMBOLS] = {
    const fn weight(class: usize) -> usize {
        if class <= 2 * EXACT { class.div_ceil(2) } else { EXACT + 2 * (class - 2 * EXACT) }
    }
    let mut out = [0; SYMBOLS];
    let (mut n, mut now) = (0, 0);
    while n < SYMBOLS {
        let mut s = 0;
        while s < SYMBOLS {
            let [g, r, b] = classes(s);
            let w = if s < PIXELS { weight(g) + weight(r) + weight(b) } else if s < ESCAPE { (s - PIXELS) % LENGTHS / 2 } else { 0 };
            if w == now { out[n] = s as u16; n += 1 }
            s += 1;
        }
        now += 1;
    }
    out
};
fn place(i: usize, small: bool) -> usize { if small { i } else { ORDER[i] as usize } }

/// Stores code lengths as pairs of numbers: symbols without a code to skip, change of the length (0, -1, 1, -2, 2 ...).
fn write_lengths(w: &mut Writer, len: &[u8], small: bool) {
    w.reserve(5 * len.len() + 2);
    w.number(len.iter().filter(|&&l| l > 0).count() as u32);
    let (mut skip, mut before) = (0, 6);
    for l in (0..len.len()).map(|i| len[place(i, small)] as i32) {
        if l == 0 { skip += 1; continue }
        w.number(skip);
        w.number(((l - before) << 1 ^ (l - before) >> 31) as u32);
        (skip, before) = (0, l);
    }
}
/// Reads the code lengths of a table and fills it with `entry(symbol, length)`.
fn read_table<const N: usize>(r: &mut Reader, table: &mut [u32], mut entry: impl FnMut(usize, u32) -> u32) -> Option<()> {
    let (mut len, limit) = ([0u8; N], table.len().ilog2());
    let (mut i, mut l) = (0, 6);
    for _ in 0..r.number() {
        i += r.number() as usize;
        let change = r.number() as i32;
        l += change >> 1 ^ -(change & 1);
        if i >= N || l < 1 || l > limit as i32 { return None }
        len[place(i, N == SMALL_SYMBOLS)] = l as u8;
        i += 1;
    }
    for_codes(&len, limit, |s, l, code| {
        let entry = entry(s, l);
        table.iter_mut().skip(code as usize).step_by(1 << l).for_each(|e| *e = entry);
    })
}

// ---------------------------------------------------------------- decoder

/// What a pixel symbol adds to each lane: raw = bits * mul >> 21 & mask; base + raw / 2, negative if raw is odd.
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Residual { mul: [u32; 4], mask: [i16; 4], base: [i16; 4] }
const NO_RESIDUAL: Residual = Residual { mul: [0; 4], mask: [0; 4], base: [0; 4] };
fn residual(symbol: usize) -> Residual {
    let mut out = NO_RESIDUAL;
    let mut end = 0; // raw bits of this channel and of those stored after it
    for (k, lane) in classes(symbol).into_iter().zip([1, 0, 2]).rev() {
        let (base, bits, _) = class(k);
        end += bits;
        (out.mul[lane], out.mask[lane], out.base[lane]) = (1 << end, (1 << bits) - 1, base as i16);
    }
    out
}

/// Entry of a table: number of bits (raw bits of a pixel included) | activity | symbol << 20.
struct Tables { pixels: Box<[u32; CONTEXTS << BITS]>, small: [[u32; 256]; SMALL], residuals: Box<[Residual; 4096]> }
impl Tables {
    fn read(data: &[u8]) -> Option<Self> {
        let mut r = Reader::new(data);
        let (mut pixels, mut small, mut residuals) = (vec![0; CONTEXTS << BITS], [[0; 256]; SMALL], vec![NO_RESIDUAL; 4096]);
        for table in pixels.chunks_exact_mut(1 << BITS) {
            read_table::<SYMBOLS>(&mut r, table, |s, l| {
                if s < PIXELS { residuals[s] = residual(s) }
                (l + raw_bits(s)) | activity(s) | (s as u32) << 20
            })?;
        }
        for table in &mut small { read_table::<SMALL_SYMBOLS>(&mut r, table, |s, l| l | (s as u32) << 20)? }
        if !r.at_end() { return None }
        Some(Tables { pixels: pixels.try_into().ok()?, small, residuals: residuals.try_into().ok()? })
    }
}

fn band_rows(width: usize, height: usize) -> usize {
    (BAND / width).clamp(32, 1 << 16).next_multiple_of(TILE).min(height)
}

/// A vector, or None if there is no memory for it.
fn filled<T: Clone>(len: usize, value: T) -> Option<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).ok()?;
    out.resize(len, value);
    Some(out)
}

/// The pixels of a picture of this size. None if `data` is damaged or there is no memory for them.
pub fn decode(data: &[u8], width: usize, height: usize) -> Option<Vec<Pixel>> {
    let (head, mut rest) = data.split_first_chunk::<4>()?;
    let count = width.checked_mul(height).filter(|&n| n > 0 && n <= MAX_PIXELS)?;
    let mut part = |len: usize| -> Option<&[u8]> {
        let (a, b) = rest.split_at_checked(len)?;
        rest = b;
        Some(a)
    };
    // Before anything is allocated for the pixels the framing must fit. A tile takes one bit at least, so the memory is
    // also bounded by the size of the file (2 KB of pixels for each byte).
    let tables = part(u32::from_le_bytes(*head) as usize)?;
    let rows = band_rows(width, height);
    let mut bands = Vec::new();
    for top in (0..height).step_by(rows) {
        let len = u32::from_le_bytes(part(4)?.try_into().ok()?) as usize;
        let tiles = width.div_ceil(TILE) * rows.min(height - top).div_ceil(TILE);
        if len < tiles.div_ceil(8) { return None }
        bands.push(part(len)?);
    }
    if !rest.is_empty() { return None }
    let tables = Tables::read(tables)?;
    let mut out = filled(count, [0; 4])?;
    let alpha = tables.small[T_ALPHA..T_ALPHA + 2].iter().any(|t| t[0] != 0);
    let decode_band = if alpha { decode_band::<true> } else { decode_band::<false> };
    for (data, out) in bands.into_iter().zip(out.chunks_mut(rows * width)) { decode_band(data, out, width, &tables)? }
    Some(out)
}

/// Decodes a band. `A`: the picture has alpha residuals.
fn decode_band<const A: bool>(data: &[u8], out: &mut [Pixel], width: usize, t: &Tables) -> Option<()> {
    let stride = width + PAD_L + PAD_R;
    let mut r = Reader::new(data);
    let mut cells = filled(stride * (out.len() / width + 2), BLACK)?; // two rows more above the band
    let (mut above, mut active) = (filled(stride, CALM)?, filled(stride, CALM)?);
    let mut modes = filled(width.div_ceil(TILE) + 1, 0u8)?; // of the tiles in this row; the first one is not used
    let mut distance = 1;
    for (y, out) in out.chunks_exact_mut(width).enumerate() {
        if y % TILE == 0 {
            let mut left = modes[1];
            for up in &mut modes[1..] {
                r.fill();
                left = match r.small(&t.small[T_MODE + (left != *up) as usize]) {
                    SAME_LEFT => left,
                    SAME_UP => *up,
                    mode if mode < MODES => mode as u8,
                    _ => return None,
                };
                *up = left;
            }
        }
        let (done, row) = cells.split_at_mut((y + 2) * stride);
        let row = &mut row[..stride];
        row[..PAD_L].fill(done[(y + 1) * stride + PAD_L]);
        (r, distance) = decode_row::<A>(r, distance, done, row, &above, &mut active, &modes, t)?;
        let last = row[PAD_L + width - 1];
        row[PAD_L + width..].fill(last);
        active[PAD_L + width] = active[PAD_L + width - 1];
        std::mem::swap(&mut above, &mut active);
        out.iter_mut().zip(&row[PAD_L..]).for_each(|(o, &c)| *o = from_cell(c));
        if r.over > 63 { return None } // the data ended long ago: `at_end` cannot be true any more
    }
    r.at_end().then_some(())
}

/// Decodes one row. `done`: the rows above it; `above` and `active`: the activities of the row above and of this one.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn decode_row<'a, const A: bool>(
    r: Reader<'a>, mut distance: usize, done: &[Cell], row: &mut [Cell], above: &[u32], active: &mut [u32], modes: &[u8], t: &Tables,
) -> Option<(Reader<'a>, usize)> {
    let mut r = Reader { ..r }; // a copy that can live in registers
    let stride = row.len();
    let (done2, up) = done.split_at(done.len().checked_sub(stride)?);
    let up2 = &done2[done2.len().checked_sub(stride)?..];
    if up2.len() != stride || above.len() != stride || active.len() != stride { return None } // saves later checks
    let end = stride.checked_sub(PAD_R)?;
    let mut x = PAD_L;
    // the neighbours of the next pixel, and the activities; what is known ahead shortens the chain from pixel to pixel
    let (mut nw, mut n) = (lanes(&up[x - 1]), lanes(&up[x]));
    let (mut w, mut ww) = (n, n);
    let (mut a_w, mut a_n, mut a_ne) = (CALM, above[x], above[x + 1]);
    let mut around = others(a_n, a_ne, CALM, above[x - 1]);
    let (mut alpha, mut alpha_from) = (0, T_ALPHA);
    while x < end {
        let context = if A && alpha_from != T_ALPHA { AFTER_ALPHA } else { context(a_w, around) };
        r.fill();
        let mut e = t.pixels[context << BITS | r.buf as usize & ((1 << BITS) - 1)];
        let rare;
        let mut res = &t.residuals[(e >> 20) as usize];
        if e >= (PIXELS as u32) << 20 {
            r.take(e & 63);
            if A && e >> 20 == ALPHA as u32 {
                let k = r.small(&t.small[alpha_from]);
                if k == 0 || k >= CLASSES { return None }
                let (base, bits, _) = class(k);
                let raw = r.take(bits) as i32;
                alpha = ((base + (raw >> 1)) ^ -(raw & 1)) + (raw & 1);
                alpha_from = T_ALPHA + 1;
                r.fill();
                e = t.pixels[context << BITS | r.buf as usize & ((1 << BITS) - 1)];
                res = &t.residuals[(e >> 20) as usize];
                if e >= (PIXELS as u32) << 20 {
                    if e >> 20 != ESCAPE as u32 { return None }
                    r.take(e & 63);
                }
            }
            if e >> 20 == ESCAPE as u32 {
                r.fill();
                let mut symbol = 0;
                for table in &t.small[T_CLASS..T_CLASS + 3] {
                    let k = r.small(table);
                    if k >= CLASSES { return None }
                    symbol = symbol * CLASSES + k;
                }
                r.fill();
                (e, rare) = (raw_bits(symbol) | activity(symbol), residual(symbol));
                res = &rare;
            } else if e >= (PIXELS as u32) << 20 {
                let kind = (e >> 20) as usize;
                if kind >= ESCAPE { return None }
                let (base, bits) = length_base(((kind - PIXELS) % LENGTHS) as u32);
                let len = (base + r.take(bits)) as usize + 2;
                if len > end - x { return None }
                if kind >= AGAIN {
                    if kind >= MATCH {
                        r.fill();
                        let (base, bits) = length_base(r.small(&t.small[T_DISTANCE]) as u32);
                        if bits > 28 { return None }
                        distance = (base + r.take(bits)) as usize + 1;
                    }
                    copy_match(done, row, x, distance, len)?;
                } else {
                    let left = [row[x - 1]; 8];
                    for i in (x..x + len).step_by(8) {
                        let from = if kind < UP { &left } else { up[i..].first_chunk()? };
                        row[i..i + 8].copy_from_slice(from);
                    }
                }
                for i in (x..x + len).step_by(8) { active[i..i + 8].copy_from_slice(&[CALM; 8]) }
                x += len;
                (nw, n, w, ww) = (lanes(&up[x - 1]), lanes(&up[x]), lanes(&row[x - 1]), lanes(&row[x - 2]));
                (a_w, a_n, a_ne) = (CALM, above[x], above[x + 1]);
                around = others(a_n, a_ne, CALM, above[x - 1]);
                alpha_from = T_ALPHA;
                continue;
            }
        }
        // the raw bits are the last ones of the used bits: move their end to bit 21
        let used = e & 63;
        let raw = (r.buf << (used.wrapping_neg() & 63) >> 43) as u32;
        r.buf >>= used;
        r.n -= used;
        let ne = lanes(&up[x + 1]);
        let guess = predict(modes[x / TILE], &w, &n, &nw, &ne, &ww, || lanes(&up2[x]), || lanes(&up[x + 2]));
        (ww, nw, n) = (w, n, ne);
        for i in 0..4 {
            let f = (raw.wrapping_mul(res.mul[i]) >> 21) as i32 & res.mask[i] as i32;
            w[i] = (guess[i] + (((f >> 1) + res.base[i] as i32) ^ -(f & 1)) + (f & 1)) & 255;
        }
        if A {
            w[3] = (w[3] + alpha) & 255;
            if alpha == 0 { alpha_from = T_ALPHA }
            alpha = 0;
        }
        let cell = &mut row[x];
        for i in 0..4 { cell[i] = w[i] as u8 }
        let a_nee = above[x + 2];
        around = others(a_ne, a_nee, a_w, a_n);
        (a_w, a_n, a_ne) = (e & ACTIVITY, a_ne, a_nee);
        active[x] = a_w;
        x += 1;
    }
    Some((r, distance))
}

/// Copies `len` cells to `row[x..]` from `distance` cells before. They must be pixels of one row, not of its borders.
#[inline(never)]
fn copy_match(done: &[Cell], row: &mut [Cell], x: usize, distance: usize, len: usize) -> Option<()> {
    let from = (done.len() + x).checked_sub(distance)?;
    let column = from % row.len();
    if column < PAD_L || column + len > row.len() - PAD_R { return None }
    if from < done.len() {
        for i in (0..len).step_by(8) { row[x + i..x + i + 8].copy_from_slice(&done[from + i..][..8]) }
    } else {
        for i in 0..len { row[x + i] = row[column + i] }
    }
    Some(())
}

// ---------------------------------------------------------------- encoder

const CANDIDATES: usize = 5; // predictors priced exactly for a tile: with 3, 12 % faster and 0.2 % of the PNG size worse
const LIMIT: u32 = 4; // only predictors whose rough cost is at most 1 / LIMIT above the best one
const PRICE_ONE: u32 = 64; // prices are in 1/64 bit
const PRICE_RARE: u16 = 14 * 64; // of a pixel symbol without a code of its own
const HASH_BITS: u32 = 13;
const PLACE: u32 = (1 << 22) - 1;

/// A symbol to write: its table (pixel tables first, then the small ones) and its raw bits.
#[derive(Clone, Copy)]
struct Unit { symbol: u16, table: u8, bits: u8, raw: u32 }
const NO_UNIT: Unit = Unit { symbol: 0, table: 0, bits: 0, raw: 0 };

/// A run or a match in a row.
struct Skip { x: usize, len: usize, unit: Unit, distance: Option<Unit> }

/// Residual byte -> class, number of raw bits, raw bits.
fn class_of(byte: usize) -> (u8, u8, u8) {
    let r = byte as u8 as i8 as i32;
    if r.unsigned_abs() as usize <= EXACT { return (if r > 0 { 2 * r - 1 } else { -2 * r } as u8, 0, 0) }
    let k = (0..CLASSES).rev().find(|&k| class(k).0 <= r.abs()).unwrap();
    (k as u8, class(k).1 as u8, ((r.abs() - class(k).0) << 1 | (r < 0) as i32) as u8)
}

/// Eight cells, lane by lane.
type Row = [i16; 4 * TILE];
/// A tile and its neighbourhood: 12 columns and TILE + 2 rows, the first pixel of the tile at (2, 2).
struct Tile {
    rows: [[i16; 48]; TILE + 2],
    active: [u32; 256], // activities in rows of 16
    units: [Unit; 64], // the result; `table` holds the residual of alpha
}
impl Tile {
    /// Place of pixel `k` of the tile in `active`.
    #[inline(always)]
    fn at(k: usize) -> usize { (k / TILE + 2) * 16 + k % TILE + 2 }
    #[inline(always)]
    fn row(&self, x: usize, y: usize) -> &Row { self.rows[y][4 * x..][..4 * TILE].try_into().unwrap() }
    #[inline(always)]
    fn predict(&self, mode: u8, y: usize) -> Row {
        let (w, n, nw, ne, ww) = (self.row(1, y + 2), self.row(2, y + 1), self.row(1, y + 1), self.row(3, y + 1), self.row(0, y + 2));
        predict_row(mode, w, n, nw, ne, ww, || *self.row(2, y), || *self.row(4, y + 1))
    }
}

/// Number of equal cells from `a` and from `b` on.
#[inline(always)]
fn equal_cells(cells: &[Cell], a: usize, b: usize, max: usize) -> usize {
    let (a, b) = (&cells[a..][..max], &cells[b..][..max]);
    let blocks = a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0).take_while(|(a, b)| a == b).count() * 8;
    blocks + a[blocks..].iter().zip(&b[blocks..]).take_while(|(a, b)| a == b).count()
}

struct Encoder {
    width: usize,
    stride: usize,
    class_of: [(u8, u8, u8); 256],
    priced: [[u32; 256]; 4], // residual byte of a lane -> its part of the pixel symbol | price of its raw bits << 12
    activity_of: [u32; 4096],
    pixel_counts: Vec<[u32; SYMBOLS]>, // per context
    small_counts: [[u32; SMALL_SYMBOLS]; SMALL],
    prices: Vec<[u16; 4096]>, // of pixel symbols per context, without their raw bits
    mode_prices: [[u16; SMALL_SYMBOLS]; 2],
    done: usize, // pixels
    next_prices: usize,
    recent: Box<[u32; 1 << HASH_BITS]>, // hash of three cells -> last place of such cells | ten more bits of the hash << 22
    same: Vec<u8>, // per pixel of a row: bit 0 if equal to the left pixel, bit 1 if equal to the upper one
}

impl Encoder {
    fn new(width: usize) -> Self {
        let lane = |weight: usize| std::array::from_fn(|r| (class_of(r).0 as u32 * weight as u32) | (class_of(r).1 as u32 * PRICE_ONE) << 12);
        let alpha = std::array::from_fn(|r| if r == 0 { 0 } else { (8 * PRICE_ONE) << 12 }); // about two symbols
        // until there are counts, a pixel costs more the larger its residuals are
        let price = |s: usize| classes(s.min(PIXELS - 1)).iter().map(|&k| 1.0 + 0.3 * class(k).2 as f32).sum::<f32>().min(14.0);
        let mode_price = |same: [u16; 2]| std::array::from_fn(|s| PRICE_ONE as u16 * match s { SAME_LEFT => same[0], SAME_UP => same[1], _ => 5 });
        Encoder {
            width, stride: width + PAD_L + PAD_R,
            class_of: std::array::from_fn(class_of), activity_of: std::array::from_fn(activity),
            priced: [lane(CLASSES), lane(CLASSES * CLASSES), lane(1), alpha],
            pixel_counts: vec![[0; SYMBOLS]; CONTEXTS], small_counts: [[0; SMALL_SYMBOLS]; SMALL],
            prices: vec![std::array::from_fn(|s| (price(s) * PRICE_ONE as f32) as u16); CONTEXTS],
            mode_prices: [mode_price([1, 2]), mode_price([2, 3])], done: 0, next_prices: 2048,
            recent: vec![0; 1 << HASH_BITS].try_into().unwrap(), same: Vec::new(),
        }
    }

    /// Prices from the symbols so far.
    fn update_prices(&mut self) {
        let price = |count: u32, total: u32| ((total as f32 / count as f32).log2() * PRICE_ONE as f32).max(8.0) as u16;
        for (counts, prices) in self.pixel_counts.iter().zip(&mut self.prices) {
            let total = counts.iter().sum();
            if total < 256 { continue }
            for (p, &c) in prices.iter_mut().zip(&counts[..PIXELS]) {
                *p = if c > total / 2500 { price(c, total).min(PRICE_RARE) } else { PRICE_RARE };
            }
        }
        for (counts, prices) in self.small_counts[T_MODE..].iter().zip(&mut self.mode_prices) {
            let total = counts.iter().sum::<u32>() + SMALL_SYMBOLS as u32;
            for (p, &c) in prices.iter_mut().zip(counts) { *p = price(c + 1, total) }
        }
    }

    /// Turns a band of pixels into symbols.
    fn band(&mut self, px: &[Pixel]) -> Vec<Unit> {
        let (width, stride, height) = (self.width, self.stride, px.len() / self.width);
        let mut cells = vec![BLACK; stride * (height + 2)];
        for (y, px) in px.chunks_exact(width).enumerate() {
            let (done, row) = cells.split_at_mut((y + 2) * stride);
            row[..PAD_L].fill(done[(y + 1) * stride + PAD_L]);
            row[PAD_L..].iter_mut().zip(px).for_each(|(c, &p)| *c = to_cell(p));
            row[PAD_L + width..stride].fill(to_cell(px[width - 1]));
        }
        self.recent.fill(0);
        let tiles = width.div_ceil(TILE);
        // per tile: the predictor, the price of a pixel, a bit for each pixel that is not in a run or match
        let (mut modes, mut costs, mut coded) = (vec![0u8; tiles], vec![8 * PRICE_ONE; tiles], vec![0u64; tiles]);
        // the row above the tiles, then their rows
        let (mut active, mut units) = (vec![CALM; stride * (TILE + 1)], vec![NO_UNIT; stride * (TILE + 1)]);
        let mut tile = Tile { rows: [[0; 48]; TILE + 2], active: [CALM; 256], units: [NO_UNIT; 64] };
        let (mut skips, mut distance, mut out) = (Vec::new(), 1, Vec::with_capacity(px.len() / 2));
        for top in (0..height).step_by(TILE) {
            let rows = TILE.min(height - top);
            for (t, coded) in coded.iter_mut().enumerate() {
                let row = (1u64 << TILE.min(width - t * TILE)) - 1;
                *coded = (0..rows).fold(0, |all, y| all | row << (y * TILE));
            }
            skips.clear();
            let mut ends = [0; TILE + 1];
            for y in 0..rows {
                self.find_skips(&cells, top + y, &mut distance, &costs, &mut coded, &mut skips);
                ends[y + 1] = skips.len();
            }
            active.copy_within(stride * TILE.., 0);
            active[stride..].fill(CALM);
            let mut left = modes[0];
            for t in 0..tiles {
                let up = std::mem::replace(&mut modes[t], left);
                if coded[t] != 0 {
                    // the tile gets a small copy of everything around it
                    let (from, a) = (top * stride + PAD_L + t * TILE - 2, stride + PAD_L + t * TILE);
                    for (y, row) in tile.rows[..rows + 2].iter_mut().enumerate() {
                        let cells: &[u8; 48] = cells[from + y * stride..][..12].as_flattened().try_into().unwrap();
                        *row = std::array::from_fn(|k| cells[k] as i16);
                    }
                    tile.active[16..32].copy_from_slice(&active[a - stride - 2..][..16]);
                    for y in 0..TILE {
                        let row = &mut tile.active[Tile::at(y * TILE) - 2..][..TILE + 2];
                        row[..2].copy_from_slice(&active[a + y * stride - 2..][..2]);
                        row[2..].fill(CALM);
                    }
                    let (mode, price) = self.choose_mode(&mut tile, coded[t], left, up);
                    (modes[t], costs[t]) = (mode, price / coded[t].count_ones());
                    for y in 0..rows {
                        active[a + y * stride..][..TILE].copy_from_slice(&tile.active[Tile::at(y * TILE)..][..TILE]);
                        units[a + y * stride..][..TILE].copy_from_slice(&tile.units[y * TILE..][..TILE]);
                    }
                }
                let symbol = if modes[t] == left { SAME_LEFT } else if modes[t] == up { SAME_UP } else { modes[t] as usize };
                self.push(&mut out, Unit { symbol: symbol as u16, table: (CONTEXTS + T_MODE + (left != up) as usize) as u8, ..NO_UNIT });
                left = modes[t];
            }
            for y in 0..rows {
                let row = (y + 1) * stride + PAD_L;
                self.write_row(&active, &units, row, &skips[ends[y]..ends[y + 1]], &mut out);
                active[row + width] = active[row + width - 1];
            }
            self.done += rows * width;
            if self.done >= self.next_prices {
                self.update_prices();
                self.next_prices = self.done * 2;
            }
        }
        out
    }

    /// Finds the runs and matches of a row and takes their pixels out of `coded`.
    fn find_skips(&mut self, cells: &[Cell], y: usize, distance: &mut usize, costs: &[u32], coded: &mut [u64], out: &mut Vec<Skip>) {
        let (width, stride) = (self.width, self.stride);
        let start = (y + 2) * stride + PAD_L;
        let (row, before, above) = (&cells[start..][..width + 3], &cells[start - 1..][..width], &cells[start - stride..][..width]);
        self.same.clear();
        self.same.extend(row[..width].iter().zip(before).zip(above).map(|((c, l), u)| (c == l) as u8 | ((c == u) as u8) << 1));
        self.same.push(0);
        let mut x = 0;
        while x < width {
            let (i, run) = (start + x, self.same[x] & self.same[x + 1]);
            let (mut kind, mut len) = (LEFT, 0);
            if run != 0 {
                let length = |bit: u8| if run & bit == 0 { 0 } else { self.same[x..].iter().take_while(|&s| s & bit != 0).count() };
                let (left, up) = (length(1), length(2));
                (kind, len) = if up > left { (UP, up.min(MAX_RUN)) } else { (LEFT, left.min(MAX_RUN)) };
            } else {
                let [a, b, c] = row[x..].first_chunk::<3>().unwrap().map(u32::from_le_bytes);
                let hash = ((a.wrapping_mul(0x9E37_79B1) ^ b).wrapping_mul(0x85EB_CA6B) ^ c).wrapping_mul(0xC2B2_AE35);
                let entry = std::mem::replace(&mut self.recent[(hash >> (32 - HASH_BITS)) as usize], hash << 22 | i as u32 & PLACE);
                let (again, recent) = (i.saturating_sub(*distance), (entry & PLACE) as usize);
                let mut best = 0;
                if cells[again..].first_chunk() == Some(&[row[x], row[x + 1]]) {
                    (len, best) = self.gain(cells, i, again, x, costs, 7);
                    kind = AGAIN;
                }
                if (entry ^ hash << 22) <= PLACE && recent < i && cells.len() <= PLACE as usize {
                    let (n, gain) = self.gain(cells, i, recent, x, costs, 13 + (i - recent).ilog2());
                    if gain > best { (kind, len, *distance) = (MATCH, n, i - recent) }
                }
            }
            if len < 2 { x += 1; continue }
            let unit = |v: usize, first: usize, table: usize| {
                let (class, raw, bits) = length_class(v as u32);
                Unit { symbol: (first + class) as u16, table: table as u8, bits: bits as u8, raw }
            };
            let mut skip = Skip { x, len, unit: unit(len - 2, kind, 0), distance: None };
            if kind == MATCH { skip.distance = Some(unit(*distance - 1, 0, CONTEXTS + T_DISTANCE)) }
            out.push(skip);
            let end = x + len;
            while x < end {
                let n = (TILE - x % TILE).min(end - x);
                coded[x / TILE] &= !(((1 << n) - 1) << (y % TILE * TILE + x % TILE));
                x += n;
            }
        }
    }

    /// Length of the match of the cells from `i` (pixel `x` of the row) and from `at`, and what it saves. (0, 0) if nothing.
    #[inline(never)]
    fn gain(&self, cells: &[Cell], i: usize, at: usize, x: usize, costs: &[u32], bits: u32) -> (usize, u32) {
        let (column, end) = (at % self.stride, PAD_L + self.width);
        if at >= i || column < PAD_L || column >= end { return (0, 0) }
        let n = equal_cells(cells, i, at, (self.width - x).min(MAX_RUN).min(end - column));
        let worth: u32 = (x..x + n).filter(|&x| self.same[x] == 0).map(|x| costs[x / TILE]).sum();
        if n < 2 || worth <= bits * PRICE_ONE { (0, 0) } else { (n, worth - bits * PRICE_ONE) }
    }

    /// Picks the predictor of a tile: ranks all by a rough cost on three rows, then prices the best ones exactly.
    /// Leaves the symbols and activities of the tile in `t`. Returns the predictor and its price.
    fn choose_mode(&self, t: &mut Tile, coded: u64, left: u8, up: u8) -> (u8, u32) {
        let mode_price = |m: usize| {
            let symbol = if m == left as usize { SAME_LEFT } else if m == up as usize { SAME_UP } else { m };
            self.mode_prices[(left != up) as usize][symbol] as u32
        };
        let mut rough: [u32; MODES] = std::array::from_fn(mode_price);
        let few = coded.count_ones() < 12;
        for y in (0..TILE).filter(|y| few || matches!(y, 1 | 4 | 6)) {
            let bits = coded >> (y * TILE) & 255;
            if bits == 0 { continue }
            let on: Row = std::array::from_fn(|k| if k % 4 < 3 { -((bits >> (k / 4) & 1) as i16) } else { 0 });
            for (m, rough) in rough.iter_mut().enumerate() {
                let (guess, own) = (t.predict(m as u8, y), t.row(2, y + 2));
                let mut sum = 0u16;
                for k in 0..4 * TILE {
                    let d = guess[k] - own[k]; // its cost is about twice its logarithm
                    let zeros = (d.wrapping_mul(d) as u16).wrapping_add(1).leading_zeros() as i16;
                    sum += ((15 - zeros) & on[k]) as u16;
                }
                *rough += sum as u32 * if few { 43 } else { 115 };
            }
        }
        let (mut best, mut limit) = ((u32::MAX, 0), u32::MAX);
        for _ in 0..CANDIDATES {
            let (m, cost) = rough.iter().copied().enumerate().min_by_key(|x| x.1).unwrap();
            if cost > limit { break }
            limit = limit.min(cost + cost / LIMIT + PRICE_ONE);
            rough[m] = u32::MAX;
            best = best.min((self.price_mode::<false>(m as u8, t, coded, mode_price(m), best.0), m as u8));
        }
        self.price_mode::<true>(best.1, t, coded, 0, u32::MAX);
        (best.1, best.0)
    }

    /// The exact price of a tile with one predictor, or something not below `limit`. `KEEP`: stores its symbols instead.
    #[inline(never)]
    fn price_mode<const KEEP: bool>(&self, mode: u8, t: &mut Tile, coded: u64, start: u32, limit: u32) -> u32 {
        let (prices, mut price): (&[[u16; 4096]; CONTEXTS], u32) = (self.prices[..].try_into().unwrap(), start);
        for y in 0..TILE {
            let mut bits = coded >> (y * TILE) & 255;
            if bits == 0 { continue }
            let (guess, own) = (t.predict(mode, y), t.row(2, y + 2));
            let r: [u8; 4 * TILE] = std::array::from_fn(|k| (own[k] - guess[k]) as u8);
            while bits != 0 {
                let x = bits.trailing_zeros() as usize & 7;
                bits &= bits - 1;
                let r = [r[4 * x], r[4 * x + 1], r[4 * x + 2], r[4 * x + 3]];
                let info = self.priced[0][r[0] as usize] + self.priced[1][r[1] as usize] + self.priced[2][r[2] as usize] + self.priced[3][r[3] as usize];
                let (i, symbol) = (Tile::at(y * TILE + x) & 255, info as usize & 4095);
                if KEEP {
                    let [(_, g, g_raw), (_, r_, r_raw), (_, b, b_raw)] = [1, 0, 2].map(|l| self.class_of[r[l] as usize]);
                    let raw = g_raw as u32 | (r_raw as u32) << g | (b_raw as u32) << (g + r_);
                    t.units[y * TILE + x] = Unit { symbol: symbol as u16, table: r[3], bits: g + r_ + b, raw };
                } else {
                    let active = |back: usize| t.active[(i - back) & 255];
                    let context = context(active(1), others(active(16), active(15), active(2), active(17)));
                    price += prices[context & 31][symbol] as u32 + (info >> 12);
                }
                t.active[i] = self.activity_of[symbol];
            }
            if price >= limit { break }
        }
        price
    }

    /// Puts the symbols of a row together; `row` is the place of its first pixel in `active` and `units`.
    fn write_row(&mut self, active: &[u32], units: &[Unit], row: usize, skips: &[Skip], out: &mut Vec<Unit>) {
        let width = self.width;
        let (own, up) = (&active[row - 2..][..width + 3], &active[row - self.stride - 2..][..width + 3]); // from x = -2 on
        let (units, mut skips) = (&units[row..][..width], skips.iter().peekable());
        let (mut x, mut alpha_from) = (0, T_ALPHA);
        while x < width {
            let context = context(own[x + 1], others(up[x + 2], up[x + 3], own[x], up[x + 1]));
            let table = if alpha_from != T_ALPHA { AFTER_ALPHA } else { context } as u8;
            if let Some(skip) = skips.next_if(|s| s.x == x) {
                self.push(out, Unit { table, ..skip.unit });
                if let Some(unit) = skip.distance { self.push(out, unit) }
                x += skip.len;
                alpha_from = T_ALPHA;
                continue;
            }
            let (class, bits, raw) = self.class_of[units[x].table as usize]; // of alpha
            if class > 0 {
                self.push(out, Unit { symbol: ALPHA as u16, table, ..NO_UNIT });
                self.push(out, Unit { symbol: class as u16, table: (CONTEXTS + alpha_from) as u8, bits, raw: raw as u32 });
            }
            alpha_from = T_ALPHA + (class > 0) as usize;
            self.push(out, Unit { table, ..units[x] });
            x += 1;
        }
    }

    #[inline(always)]
    fn push(&mut self, out: &mut Vec<Unit>, unit: Unit) {
        match self.pixel_counts.get_mut(unit.table as usize) {
            Some(counts) => counts[unit.symbol as usize] += 1,
            None => self.small_counts[unit.table as usize - CONTEXTS][unit.symbol as usize] += 1,
        }
        out.push(unit);
    }
}

/// Encodes a picture. Empty if `width` does not fit the number of pixels.
pub fn encode(px: &[Pixel], width: usize) -> Vec<u8> {
    let height = px.len().checked_div(width).unwrap_or(0);
    if height == 0 || width * height != px.len() || px.len() > MAX_PIXELS { return Vec::new() }
    let mut e = Encoder::new(width);
    let bands: Vec<Vec<Unit>> = px.chunks(band_rows(width, height) * width).map(|px| e.band(px)).collect();
    // rare pixels get no code of their own
    for counts in &mut e.pixel_counts {
        let mut rare = (counts.iter().sum::<u32>() / 5000).max(2);
        while counts.iter().filter(|&&c| c > rare).count() > 1500 { rare *= 2 }
        for s in (0..PIXELS).filter(|&s| (1..=rare).contains(&counts[s])).collect::<Vec<_>>() {
            for (i, k) in classes(s).into_iter().enumerate() { e.small_counts[T_CLASS + i][k] += counts[s] }
            counts[ESCAPE] += std::mem::take(&mut counts[s]);
        }
    }
    let mut w = Writer::new(Vec::new());
    let mut table = |counts: &[u32], small: bool| -> Vec<u32> { // code | length << 16 of every symbol, 0 if it has none
        let (limit, mut codes) = (if small { 8 } else { BITS }, vec![0; 4096]);
        let len = code_lengths(counts, limit);
        write_lengths(&mut w, &len, small);
        for_codes(&len, limit, |s, l, code| codes[s] = code | l << 16).unwrap();
        codes
    };
    let mut codes: Vec<Vec<u32>> = e.pixel_counts.iter().map(|c| table(c, false)).collect();
    codes.extend(e.small_counts.iter().map(|c| table(c, true)));
    let tables = w.finish();

    let mut out = (tables.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&tables);
    for units in bands {
        let start = out.len();
        out.extend_from_slice(&[0; 4]);
        let mut w = Writer::new(out);
        w.reserve(6 * units.len());
        for u in units {
            let (table, symbol) = (u.table as usize, u.symbol as usize);
            let code = codes[table][symbol & 4095];
            if table < CONTEXTS && code > 0 {
                w.put(code & 0xFFFF | u.raw << (code >> 16), (code >> 16) + u.bits as u32); // at most 32 bits
                continue;
            }
            if code > 0 { w.code(code) } else {
                w.code(codes[table][ESCAPE]);
                for (i, k) in classes(symbol).into_iter().enumerate() { w.code(codes[CONTEXTS + T_CLASS + i][k]) }
            }
            w.put(u.raw, u.bits as u32);
        }
        out = w.finish();
        let len = (out.len() - start - 4) as u32;
        out[start..start + 4].copy_from_slice(&len.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(seed: &mut u64) -> usize {
        *seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        (*seed >> 33) as usize
    }

    /// Behind the checksum: whoever makes a file by hand can make the checksum fit. Run with overflow checks (a plain
    /// `cargo test`) these files must neither panic nor take long.
    #[test]
    fn hostile_files_do_not_panic() {
        let mut seed = 11;
        for kind in 0..4 {
            let (w, h) = [(61, 40), (700, 3), (3, 500), (64, 64)][kind];
            let px: Vec<Pixel> = (0..w * h).map(|i| {
                let n = next(&mut seed);
                match kind {
                    0 => [(i % w) as u8 + (n & 3) as u8, (i / w) as u8, (n >> 9 & 7) as u8, 255],
                    1 => (n as u32).to_le_bytes(),
                    2 => [[1, 2, 3, 255], [90, 80, 7, 9], [0; 4]][i / 7 % 3],
                    _ => [(i % 9 * 20) as u8, 7, (i % w) as u8, (i / 50) as u8],
                }
            }).collect();
            let good = encode(&px, w);
            assert!(decode(&good, w, h).as_ref() == Some(&px));
            for (w, h) in [(0, 5), (MAX_PIXELS, 2), (usize::MAX, usize::MAX)] { assert!(decode(&good, w, h).is_none()) }
            // another size may be accepted (a row that repeats takes a bit or two): the checksum of the file covers it
            for (w, h) in [(w, h + 1), (w + 1, h), (h, w + 1)] { decode(&good, w, h); }
            for _ in 0..1500 {
                let mut bad = good.clone();
                for _ in 0..1 + next(&mut seed) % 4 {
                    // mostly in the tables, where a change does the most
                    let part = if next(&mut seed) % 3 > 0 { bad.len().min(400) } else { bad.len() };
                    let at = next(&mut seed) % part;
                    match next(&mut seed) % 5 {
                        0 => bad[at] = next(&mut seed) as u8,
                        1 => bad[at] = [0, 255][next(&mut seed) % 2],
                        2 => { let to = (at + 1 + next(&mut seed) % 40).min(bad.len()); bad[at..to].fill(255) }
                        3 if bad.len() > 50 => { bad.remove(at); }
                        _ => bad[at] ^= 1 << (next(&mut seed) % 8),
                    }
                }
                if let Some(back) = decode(&bad, w, h) { assert_eq!(back.len(), w * h) }
            }
        }
    }
}
}
#[cfg(feature = "png")]
pub mod png {
//! PNG to kyomi and back, without losing anything a viewer or a person would miss.

use crate::{Error, Extras};
use std::io::Cursor;

const HEAD: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Chunks kept as they are for the way back.
const KEPT: [&[u8; 4]; 6] = [b"tEXt", b"zTXt", b"iTXt", b"pHYs", b"tIME", b"sRGB"];

/// The chunks of a PNG, from after its first eight bytes: name, body, the whole chunk. Ends early if one is cut off.
fn chunks(bytes: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8], &[u8])> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(*rest.first_chunk()?) as usize;
        let (whole, more) = rest.split_at_checked(size.checked_add(12)?)?;
        rest = more;
        Some((whole[4..].first_chunk()?, &whole[8..8 + size], whole))
    })
}

/// The PNG as a kyomi file. `None` if it is no complete PNG, has more than `max_pixels` pixels, or says something a
/// kyomi file cannot: more than 8 bits per channel, animation, colours described other than by sRGB or a profile.
/// The result is decoded once more and compared, so the PNG may be deleted. It can be larger than the PNG.
pub fn pack(png: &[u8], max_pixels: usize) -> Option<Vec<u8>> {
    let (mut kept, mut exif, mut srgb, mut icc, mut described, mut ended) = (Vec::new(), None, false, false, false, false);
    for (name, body, whole) in chunks(png.strip_prefix(HEAD)?) {
        match name {
            b"IHDR" => if *body.get(8)? > 8 { return None },
            b"IEND" => { ended = true; break }
            b"iCCP" => icc = true,
            b"gAMA" | b"cHRM" => described = true,
            b"eXIf" => exif = Some(body.to_vec()),
            // no part of the picture, or only of use together with a palette
            b"PLTE" | b"tRNS" | b"IDAT" | b"bKGD" | b"sBIT" | b"hIST" | b"iDOT" => {}
            _ if KEPT.contains(&name) => { srgb |= name == b"sRGB"; kept.extend_from_slice(whole) }
            _ => return None,
        }
    }
    if !ended || described && !srgb && !icc { return None }

    let limits = png::Limits { bytes: max_pixels.checked_mul(8)?.saturating_add(1 << 20) };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(png), limits);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    if u64::from(width) * u64::from(height) > max_pixels.min(crate::MAX_PIXELS) as u64 { return None }
    let profile = reader.info().icc_profile.as_ref().map(|p| p.to_vec());
    let mut raw = vec![0; reader.output_buffer_size()?];
    let colors = reader.next_frame(&mut raw).ok()?.color_type;
    let rgba = match colors {
        png::ColorType::Rgba => raw,
        png::ColorType::Rgb => raw.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        // the profile of a grey picture does not fit RGB; one that cannot be read is lost
        _ if icc => return None,
        png::ColorType::Grayscale => raw.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::GrayscaleAlpha => raw.as_chunks::<2>().0.iter().flat_map(|&[v, a]| [v, v, v, a]).collect(),
        png::ColorType::Indexed => return None,
    };
    if icc != profile.is_some() { return None }
    let extras = Extras { icc: profile, exif, png_chunks: (!kept.is_empty()).then_some(kept) };
    let file = crate::encode(&rgba, width, height, &extras).ok()?;
    let back = crate::decode(&file, max_pixels).ok()?;
    (back.rgba == rgba && back.extras == extras).then_some(file)
}

/// The file as a PNG, with the notes of the PNG it was made from.
pub fn unpack(file: &[u8], max_pixels: usize) -> Result<Vec<u8>, Error> {
    let picture = crate::decode(file, max_pixels)?;
    let pixels = picture.rgba.as_chunks::<4>().0;
    let mut info = png::Info::with_size(picture.width, picture.height);
    info.bit_depth = png::BitDepth::Eight;
    info.icc_profile = picture.extras.icc.map(Into::into);
    let solid = pixels.iter().all(|p| p[3] == 255);
    info.color_type = if solid { png::ColorType::Rgb } else { png::ColorType::Rgba };
    let failed = |_| Error::Damaged;
    let mut out = Vec::new();
    let mut writer = png::Encoder::with_info(&mut out, info).and_then(|e| e.write_header()).map_err(failed)?;
    if let Some(exif) = picture.extras.exif { writer.write_chunk(png::chunk::eXIf, &exif).map_err(failed)? }
    // the file may come from anybody: only whole chunks of the known kinds
    for (name, body, _) in chunks(&picture.extras.png_chunks.unwrap_or_default()) {
        if KEPT.contains(&name) { writer.write_chunk(png::chunk::ChunkType(*name), body).map_err(failed)? }
    }
    if solid {
        let rgb: Vec<u8> = pixels.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
        writer.write_image_data(&rgb)
    } else {
        writer.write_image_data(&picture.rgba)
    }.and_then(|()| writer.finish()).map_err(failed)?;
    Ok(out)
}
}

use std::fmt;

/// The first bytes of every file.
pub const MAGIC: [u8; 4] = *b"\x8AKYO";
/// The file extension used by the command line tool.
pub const EXTENSION: &str = "kyo";
/// The most pixels a picture can have.
pub const MAX_PIXELS: usize = codec::MAX_PIXELS;
const VERSION: u32 = 1;
const HEAD: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Not a kyomi file at all.
    NotKyomi,
    /// Made by a newer version of this library.
    Unsupported,
    /// Cut off or changed, or there was no memory for the pixels.
    Damaged,
    /// More pixels than the caller or the format allows.
    TooLarge,
    /// The number of bytes does not fit width and height, or the picture is empty.
    WrongSize,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Error::NotKyomi => "not a kyomi picture",
            Error::Unsupported => "made by a newer version of kyomi",
            Error::Damaged => "the file is damaged",
            Error::TooLarge => "the picture is too large",
            Error::WrongSize => "the pixels do not fit the size of the picture",
        })
    }
}
impl std::error::Error for Error {}

/// What a file says beside its pixels.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extras {
    /// ICC colour profile.
    pub icc: Option<Vec<u8>>,
    /// EXIF, starting with the TIFF header ("II*\0" or "MM\0*").
    pub exif: Option<Vec<u8>>,
    /// Whole PNG chunks (length, name, body, CRC) for the way back to PNG: texts, resolution, time.
    pub png_chunks: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Four bytes for each pixel, row by row, alpha not multiplied in.
    pub rgba: Vec<u8>,
    pub extras: Extras,
}

/// Width and height, without decoding. `None` if it is not a kyomi file. Works on the first 20 bytes.
pub fn size(file: &[u8]) -> Option<(u32, u32)> {
    let head = file.first_chunk::<HEAD>().filter(|h| h[..4] == MAGIC)?;
    Some((word(head, 12)?, word(head, 16)?))
}

/// The file of a picture: RGBA, row by row, alpha not multiplied in. The same picture always gives the same file.
pub fn encode(rgba: &[u8], width: u32, height: u32, extras: &Extras) -> Result<Vec<u8>, Error> {
    let (pixels, rest) = rgba.as_chunks::<4>();
    let count = u64::from(width) * u64::from(height);
    if count == 0 || !rest.is_empty() || count != pixels.len() as u64 { return Err(Error::WrongSize) }
    if pixels.len() > MAX_PIXELS { return Err(Error::TooLarge) }
    let mut out = MAGIC.to_vec();
    for v in [VERSION, 0, width, height] { out.extend_from_slice(&v.to_le_bytes()) }
    let mut chunk = |name: &[u8; 4], body: &[u8]| {
        let size = u32::try_from(body.len()).map_err(|_| Error::TooLarge)?;
        out.extend_from_slice(name);
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(body);
        Ok(())
    };
    for (name, body) in [(b"icc ", &extras.icc), (b"exif", &extras.exif), (b"png ", &extras.png_chunks)] {
        if let Some(body) = body { chunk(name, body)? }
    }
    chunk(b"PIXL", &codec::encode(pixels, width as usize))?;
    let sum = checksum(&out[12..]);
    out[8..12].copy_from_slice(&sum.to_le_bytes());
    Ok(out)
}

/// The picture of a file, which may come from anybody. `max_pixels` is the most the caller wants to hold in memory.
pub fn decode(file: &[u8], max_pixels: usize) -> Result<Picture, Error> {
    let (extras, width, height, pixels) = open(file)?;
    if u64::from(width) * u64::from(height) > max_pixels.min(MAX_PIXELS) as u64 { return Err(Error::TooLarge) }
    let rgba = codec::decode(pixels, width as usize, height as usize).ok_or(Error::Damaged)?.into_flattened();
    Ok(Picture { width, height, rgba, extras })
}

/// The extras of a file, without decoding its pixels.
pub fn extras(file: &[u8]) -> Result<Extras, Error> { Ok(open(file)?.0) }

fn open(file: &[u8]) -> Result<(Extras, u32, u32, &[u8]), Error> {
    if !file.starts_with(&MAGIC) { return Err(Error::NotKyomi) }
    if word(file, 4).ok_or(Error::Damaged)? != VERSION { return Err(Error::Unsupported) }
    let (width, height) = size(file).ok_or(Error::Damaged)?;
    if word(file, 8) != Some(checksum(&file[12..])) { return Err(Error::Damaged) }
    let (mut extras, mut pixels, mut rest) = (Extras::default(), None, &file[HEAD..]);
    while !rest.is_empty() {
        let name = rest.first_chunk::<4>().ok_or(Error::Damaged)?;
        let size = word(rest, 4).ok_or(Error::Damaged)? as usize;
        let (body, more) = rest[8..].split_at_checked(size).ok_or(Error::Damaged)?;
        rest = more;
        let place = match name {
            b"PIXL" if pixels.is_none() => { pixels = Some(body); continue }
            b"icc " => &mut extras.icc,
            b"exif" => &mut extras.exif,
            b"png " => &mut extras.png_chunks,
            // like in PNG: a small first letter marks what a reader may leave out
            [b'a'..=b'z', ..] => continue,
            b"PIXL" => return Err(Error::Damaged),
            _ => return Err(Error::Unsupported),
        };
        if place.replace(body.to_vec()).is_some() { return Err(Error::Damaged) }
    }
    Ok((extras, width, height, pixels.ok_or(Error::Damaged)?))
}

fn word(bytes: &[u8], at: usize) -> Option<u32> { Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?)) }

/// CRC-32 as in PNG and zip, eight bytes at a time.
fn checksum(bytes: &[u8]) -> u32 {
    static TABLES: [[u32; 256]; 8] = {
        let mut t = [[0; 256]; 8];
        let mut i = 0;
        while i < 256 {
            let (mut c, mut k) = (i as u32, 0);
            while k < 8 { c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg()); k += 1 }
            t[0][i] = c;
            i += 1;
        }
        let mut n = 0;
        while n < 7 * 256 {
            let before = t[n / 256][n % 256];
            t[n / 256 + 1][n % 256] = (before >> 8) ^ t[0][(before & 255) as usize];
            n += 1;
        }
        t
    };
    let (eights, rest) = bytes.as_chunks::<8>();
    let c = eights.iter().fold(!0, |c, b| {
        let v = u64::from_le_bytes(*b) ^ u64::from(c);
        (0..8).fold(0, |sum, i| sum ^ TABLES[7 - i][(v >> (8 * i) & 255) as usize])
    });
    !rest.iter().fold(c, |c, &b| (c >> 8) ^ TABLES[0][((c ^ u32::from(b)) & 255) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_crc32() {
        assert_eq!(checksum(b"123456789"), 0xCBF4_3926);
        assert_eq!(checksum(b""), 0);
    }
}
