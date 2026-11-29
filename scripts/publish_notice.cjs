// Usage:
//   node scripts/publish_notice.cjs sign INPUT.json KEY_PEM OUTPUT.json
//   node scripts/publish_notice.cjs verify FILE PUBLIC_KEY_HEX
//
// sign reads an unsigned notice feed (docs/notices.md, schema 1), applies every rule of the app
// (crates/ref-core/src/notice.rs) as a hard error, converts ISO 8601 times to Unix seconds, signs the
// recursively sorted-key canonical form and writes the result atomically. `signature` is the only field
// added. verify exits 0 only when the signature matches and the same rules hold.
//
// The app rejects the whole document on any rule violation, so this tool must never sign what it would
// refuse. It is also stricter in places that cannot produce a usable file: non-ASCII object keys,
// non-integer numbers and an input that already carries a signature.
const fs = require('node:fs');
const crypto = require('node:crypto');

const MAX_BYTES = 32 * 1024;
const MAX_NOTICES = 3;
const MAX_LANGS = 16;
const MAX_TITLE = 80;
const MAX_BODY = 400;
const MAX_LINK_BYTES = 512;
const PUBLIC_KEY_ID = 'miref-release-1';
const PRODUCT = 'MiRef';
const LEVELS = new Set(['info', 'warning']);
const ID = /^[a-z0-9._-]{1,64}$/;
// semver.org's official pattern: numeric identifiers carry no leading zero.
const SEMVER = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-(?:(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+[0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*)?$/;
// A zone is mandatory: a local time would convert differently on the owner's machine than in the app.
const ISO = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,9}))?)?(Z|([+-])(\d{2}):(\d{2}))$/;
const BASE64 = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;
const U64_MAX = 18446744073709551615n;

class RuleError extends Error {}

function fail(where, message) {
  throw new RuleError(`${where}: ${message}`);
}

function isObject(value) {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function hasControl(value, allowNewline) {
  return allowNewline
    ? /[\u0000-\u0009\u000b-\u001f\u007f-\u009f]/.test(value)
    : /[\u0000-\u001f\u007f-\u009f]/.test(value);
}

// Every rule that does not depend on how times were written. Rejects the document as a whole.
function validateDocument(doc) {
  if (!isObject(doc)) fail('document', 'must be a JSON object');
  if (doc.schema !== 1) fail('schema', 'must be the number 1');
  if (doc.product !== PRODUCT) fail('product', `must be "${PRODUCT}"`);
  if (doc.public_key_id !== PUBLIC_KEY_ID) fail('public_key_id', `must be "${PUBLIC_KEY_ID}"`);
  if (!Number.isSafeInteger(doc.published_at) || doc.published_at < 0) {
    fail('published_at', 'must be non-negative Unix seconds');
  }
  if (!Array.isArray(doc.notices)) fail('notices', 'must be an array');
  if (doc.notices.length > MAX_NOTICES) fail('notices', `must hold at most ${MAX_NOTICES} notices`);
  const ids = new Set();
  doc.notices.forEach((notice, index) => {
    const where = `notices[${index}]`;
    if (!isObject(notice)) fail(where, 'must be an object');
    if (typeof notice.id !== 'string' || !ID.test(notice.id)) {
      fail(`${where}.id`, 'must match [a-z0-9._-]{1,64}');
    }
    if (ids.has(notice.id)) fail(`${where}.id`, `duplicate id "${notice.id}"`);
    ids.add(notice.id);
    if (!LEVELS.has(notice.level)) fail(`${where}.level`, 'must be "info" or "warning"');
    checkText(notice.title, `${where}.title`, MAX_TITLE, false);
    checkText(notice.body, `${where}.body`, MAX_BODY, true);
    if (notice.link !== undefined) checkLink(notice.link, `${where}.link`);
    if (notice.platforms !== undefined) {
      if (!Array.isArray(notice.platforms)) fail(`${where}.platforms`, 'must be an array of strings');
      notice.platforms.forEach((platform, i) => {
        if (typeof platform !== 'string' || platform === '') {
          fail(`${where}.platforms[${i}]`, 'must be a non-empty string');
        }
      });
    }
    for (const field of ['min_version', 'max_version']) {
      const version = notice[field];
      if (version !== undefined) checkVersion(version, `${where}.${field}`);
    }
    for (const field of ['starts_at', 'expires_at']) {
      const time = notice[field];
      if (time !== undefined && (!Number.isSafeInteger(time) || time < 0)) {
        fail(`${where}.${field}`, 'must be non-negative Unix seconds');
      }
    }
  });
  return doc;
}

function checkText(value, where, max, allowNewline) {
  if (!isObject(value)) fail(where, 'must be an object mapping language code to text');
  const languages = Object.keys(value);
  if (languages.length === 0 || languages.length > MAX_LANGS) {
    fail(where, `must hold 1 to ${MAX_LANGS} languages`);
  }
  if (!Object.hasOwn(value, 'en')) fail(where, 'must contain "en"');
  for (const language of languages) {
    const text = value[language];
    if (typeof text !== 'string') fail(`${where}.${language}`, 'must be a string');
    if (text.trim() === '') fail(`${where}.${language}`, 'must not be empty');
    if ([...text].length > max) fail(`${where}.${language}`, `must be at most ${max} characters`);
    if (hasControl(text, allowNewline)) {
      fail(`${where}.${language}`, allowNewline
        ? 'must not contain control characters other than \\n'
        : 'must not contain control characters');
    }
  }
}

// The app validates the link authority when it parses the notice (`media::validate_http_url`), so a
// link that only fails at click time must never be signed.
function checkLink(value, where) {
  if (typeof value !== 'string' || !value.startsWith('https://')) {
    fail(where, 'must be a string starting with https://');
  }
  if (Buffer.byteLength(value) > MAX_LINK_BYTES) fail(where, `must be at most ${MAX_LINK_BYTES} bytes`);
  if (/[\s\u0000-\u001f\u007f-\u009f]/.test(value)) {
    fail(where, 'must not contain whitespace or control characters');
  }
  let url;
  try { url = new URL(value); } catch { fail(where, 'must be a valid https URL'); }
  // WHATWG punycodes and lowercases the host, so check the ASCII form a browser would connect to:
  // no credentials, a non-empty host of letters, digits, '-' and '.', and no leading or trailing dot.
  const host = url.hostname;
  if (url.protocol !== 'https:' || host === '' || url.username !== '' || url.password !== ''
      || host.startsWith('.') || host.endsWith('.')
      || (!host.startsWith('[') && !/^[a-z0-9.-]+$/.test(host))) {
    fail(where, 'must be a valid https URL without embedded credentials');
  }
}

// The `semver` crate parses major/minor/patch as u64, so digits the semver grammar allows but u64
// does not are not a version the app accepts. Pre-release identifiers are compared as strings there,
// so they have no such bound.
function checkVersion(value, where) {
  if (typeof value !== 'string' || !SEMVER.test(value)) {
    fail(where, 'must be a semver version such as 0.2.0-beta.20');
  }
  for (const number of value.split('+')[0].split('-')[0].split('.')) {
    if (BigInt(number) > U64_MAX) fail(where, 'has a numeric identifier above u64');
  }
}

// Tool-only rules applied to every value, including unknown fields the app ignores.
function checkValue(value, where) {
  if (typeof value === 'string') {
    if (value.toWellFormed() !== value) fail(where, 'must be valid Unicode without lone surrogates');
    return;
  }
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value)) fail(where, 'must be an integer');
    return;
  }
  if (Array.isArray(value)) {
    value.forEach((item, index) => checkValue(item, `${where}[${index}]`));
    return;
  }
  if (isObject(value)) {
    for (const [key, item] of Object.entries(value)) {
      if (key === '' || /[^\u0000-\u007f]/.test(key)) fail(where, 'object keys must be non-empty ASCII');
      checkValue(item, `${where}.${key}`);
    }
  }
}

// ISO 8601 with a zone, or non-negative Unix seconds. Returns whole seconds.
function toUnix(value, where) {
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value) || value < 0) fail(where, 'must be non-negative Unix seconds');
    return value;
  }
  if (typeof value !== 'string') fail(where, 'must be Unix seconds or an ISO 8601 date');
  const match = ISO.exec(value);
  if (!match) fail(where, 'must be an ISO 8601 date with a zone, such as 2026-12-05T02:00:00Z');
  const [, year, month, day, hour, minute, second = '0', fraction = '', zone, sign = '+', zoneHour = '0', zoneMinute = '0'] = match;
  const millis = Number((fraction + '000').slice(0, 3));
  const utc = Date.UTC(Number(year), Number(month) - 1, Number(day), Number(hour), Number(minute), Number(second), millis);
  const at = new Date(utc);
  // Date.UTC rolls bad fields over (31 February becomes March); a real date must come back unchanged.
  if (at.getUTCFullYear() !== Number(year) || at.getUTCMonth() !== Number(month) - 1
      || at.getUTCDate() !== Number(day) || at.getUTCHours() !== Number(hour)
      || at.getUTCMinutes() !== Number(minute) || at.getUTCSeconds() !== Number(second)) {
    fail(where, 'is not a real date');
  }
  const offsetMinutes = zone === 'Z' ? 0 : (sign === '-' ? -1 : 1) * (Number(zoneHour) * 60 + Number(zoneMinute));
  if (Number(zoneHour) > 23 || Number(zoneMinute) > 59) fail(where, 'has an invalid zone offset');
  const seconds = Math.floor((utc - offsetMinutes * 60_000) / 1000);
  if (seconds < 0) fail(where, 'must not be before 1970');
  return seconds;
}

function normalizeTimes(doc) {
  if (doc.published_at === undefined) doc.published_at = Math.floor(Date.now() / 1000);
  else doc.published_at = toUnix(doc.published_at, 'published_at');
  if (!Array.isArray(doc.notices)) return;
  doc.notices.forEach((notice, index) => {
    if (!isObject(notice)) return;
    for (const field of ['starts_at', 'expires_at']) {
      if (notice[field] !== undefined) notice[field] = toUnix(notice[field], `notices[${index}].${field}`);
    }
  });
}

// Byte-for-byte the canonical form the app signs (`crates/ref-core/src/update.rs::write_object`):
// keys sorted at every level and serialized directly. Rebuilding a plain object and calling
// JSON.stringify is not equivalent: ECMA-262 enumerates array-index keys ("0", "2", "10") first in
// numeric order whatever the insertion order, and `sorted["__proto__"] = …` sets the prototype
// instead of an own property. Keys are sorted the way Rust sorts strings; every key that can reach
// here is ASCII (checkValue rejects the rest), so code-unit order equals Rust's UTF-8 byte order.
function serialize(value) {
  if (Array.isArray(value)) return `[${value.map(serialize).join(',')}]`;
  if (isObject(value)) {
    const keys = Object.keys(value).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${keys.map((key) => `${JSON.stringify(key)}:${serialize(value[key])}`).join(',')}}`;
  }
  if (value === null) return 'null';
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return String(value);
  if (typeof value === 'string') return JSON.stringify(value);
  throw new RuleError('document: contains a value JSON cannot carry');
}

// The bytes the app verifies: the whole document minus the root `signature`.
function canonicalBytes(doc) {
  const unsigned = { ...doc };
  delete unsigned.signature;
  return Buffer.from(serialize(unsigned), 'utf8');
}

function readBytes(file, what) {
  try { return fs.readFileSync(file); } catch { throw new RuleError(`${what} cannot be read`); }
}

function readJson(bytes, what) {
  let text;
  try { text = new TextDecoder('utf-8', { fatal: true }).decode(bytes); } catch {
    throw new RuleError(`${what} is not valid UTF-8`);
  }
  try { return JSON.parse(text); } catch { throw new RuleError(`${what} is not valid JSON`); }
}

function readSigningKey(file) {
  let key;
  try { key = crypto.createPrivateKey(fs.readFileSync(file)); } catch {
    // Filesystem and crypto errors can contain the private key path. Do not echo them.
    throw new RuleError('the signing key cannot be read as a PEM private key');
  }
  if (key.asymmetricKeyType !== 'ed25519') throw new RuleError('the signing key must be Ed25519');
  return key;
}

function writeAtomic(file, text) {
  const temporary = `${file}.${crypto.randomBytes(8).toString('hex')}.tmp`;
  try {
    fs.writeFileSync(temporary, text, { flag: 'wx', mode: 0o644 });
    fs.renameSync(temporary, file);
  } finally { fs.rmSync(temporary, { force: true }); }
}

function sign(input, keyFile, output) {
  const key = readSigningKey(keyFile);
  const bytes = readBytes(input, 'input file');
  if (bytes.length > MAX_BYTES) throw new RuleError(`document: must be at most ${MAX_BYTES} bytes`);
  const doc = readJson(bytes, 'input file');
  if (!isObject(doc)) fail('document', 'must be a JSON object');
  if (Object.hasOwn(doc, 'signature')) fail('document', 'already has a signature; sign the unsigned file');
  normalizeTimes(doc);
  checkValue(doc, 'document');
  validateDocument(doc);
  const unsigned = { ...doc };
  // Sorting means the signed bytes are exactly the written file minus `signature`.
  const canonical = canonicalBytes(unsigned);
  const signature = crypto.sign(null, canonical, key).toString('base64');
  const written = `${serialize({ ...unsigned, signature })}\n`;
  if (Buffer.byteLength(written) > MAX_BYTES) {
    throw new RuleError(`document: the signed file must be at most ${MAX_BYTES} bytes`);
  }
  try { writeAtomic(output, written); } catch { throw new RuleError('output file cannot be written'); }
  return doc.notices.length;
}

function verify(file, publicKeyHex) {
  if (typeof publicKeyHex !== 'string' || !/^[0-9a-fA-F]{64}$/.test(publicKeyHex)) {
    throw new RuleError('public key: must be 64 hex characters');
  }
  const bytes = readBytes(file, 'notice file');
  if (bytes.length > MAX_BYTES) throw new RuleError(`document: must be at most ${MAX_BYTES} bytes`);
  const doc = readJson(bytes, 'notice file');
  if (!isObject(doc)) fail('document', 'must be a JSON object');
  if (typeof doc.signature !== 'string' || !BASE64.test(doc.signature)) {
    fail('signature', 'must be base64');
  }
  const signature = Buffer.from(doc.signature, 'base64');
  if (signature.length !== 64) fail('signature', 'must be 64 bytes');
  // The app's STANDARD base64 decoder rejects non-zero trailing bits, so a re-padded signature (whose
  // decoded bytes are unchanged) must not verify here either.
  if (signature.toString('base64') !== doc.signature) {
    fail('signature', 'must be canonical base64');
  }
  // The app authenticates before it trusts any field; a tampered file must fail on the signature.
  const key = Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), Buffer.from(publicKeyHex, 'hex')]);
  if (!crypto.verify(null, canonicalBytes(doc), { key, format: 'der', type: 'spki' }, signature)) {
    fail('signature', 'does not match the public key');
  }
  const unsigned = { ...doc };
  delete unsigned.signature;
  checkValue(unsigned, 'document');
  validateDocument(unsigned);
  return unsigned.notices.length;
}

function main() {
  const [command, ...args] = process.argv.slice(2);
  try {
    if (command === 'sign' && args.length === 3) {
      const [input, keyFile, output] = args;
      console.log(`signed ${sign(input, keyFile, output)} notice(s)`);
    } else if (command === 'verify' && args.length === 2) {
      const [file, publicKeyHex] = args;
      console.log(`valid, ${verify(file, publicKeyHex)} notice(s)`);
    } else {
      console.error('Usage: node scripts/publish_notice.cjs sign INPUT.json KEY_PEM OUTPUT.json');
      console.error('       node scripts/publish_notice.cjs verify FILE PUBLIC_KEY_HEX');
      process.exitCode = 2;
    }
  } catch (error) {
    console.error(error instanceof RuleError ? `notice: ${error.message}` : 'Notice publishing failed. Check arguments and local input files.');
    process.exitCode = 1;
  }
}

if (require.main === module) main();
