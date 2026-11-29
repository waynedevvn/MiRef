// Run with: node --test scripts/tests/publish_notice.test.cjs
//
// The signing vector is the one in docs/plans/2026-11-29-update-notices.md (2.4): seed bytes 00..1f,
// known public key, canonical SHA-256 and signature. Ed25519 is deterministic, so a byte difference in
// the canonical form fails here. The full validation matrix lives in crates/ref-core; this file covers
// one rejection per rule group plus the Node-only rules.
'use strict';
const assert = require('node:assert/strict');
const { test, after } = require('node:test');
const { spawnSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const SCRIPT = path.join(__dirname, '..', 'publish_notice.cjs');
const VECTOR_PUBLIC_KEY = '03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8';
const VECTOR_SHA256 = '5f46907910f04f172bef74c8a01010628396749e1065d89278db3c3ed4053a7a';
const VECTOR_SIGNATURE = 'QnY4J+mdsxlvvDe1Ll+Y34ZV4vYiGVOKM+KoiyiGI1ARa6raW+6LxHGfR4xr7boxcJSE0/P9jBsPvVJiXOk4CQ==';

function seedKey(seed) {
  const der = Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), Buffer.from(seed)]);
  return crypto.createPrivateKey({ key: der, format: 'der', type: 'pkcs8' });
}
function publicKeyHex(key) {
  return crypto.createPublicKey(key).export({ type: 'spki', format: 'der' }).subarray(-32).toString('hex');
}

const KEY = seedKey(Array.from({ length: 32 }, (_, i) => i));
assert.equal(publicKeyHex(KEY), VECTOR_PUBLIC_KEY);

const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'miref-notice-'));
after(() => fs.rmSync(directory, { recursive: true, force: true }));
let created = 0;
const tempPath = (name) => path.join(directory, `${created++}-${name}`);

const KEY_FILE = tempPath('release-key.pem');
fs.writeFileSync(KEY_FILE, KEY.export({ type: 'pkcs8', format: 'pem' }));

const VECTOR = {
  schema: 1,
  product: 'MiRef',
  public_key_id: 'miref-release-1',
  published_at: 1795000000,
  notices: [{
    id: 'relay-maint-2026-12',
    level: 'warning',
    title: { en: 'Relay maintenance', vi: 'Bảo trì relay' },
    body: {
      en: 'Sync may pause on 5 Dec, 02:00\u201303:00 UTC.\nLocal boards keep working.',
      vi: 'Đồng bộ có thể tạm dừng "một lúc".',
    },
    link: 'https://miref.e18.us/',
    platforms: ['macos', 'windows'],
    min_version: '0.2.0-beta.20',
    max_version: '0.3.0',
    starts_at: 1795000000,
    expires_at: 1796000000,
  }],
};

function notice(overrides = {}) {
  return {
    id: 'relay-maint-2026-12',
    level: 'warning',
    title: { en: 'Relay maintenance' },
    body: { en: 'Sync may pause.\nLocal boards keep working.' },
    starts_at: 1795000000,
    expires_at: 1796000000,
    ...overrides,
  };
}

function document(notices = [notice()]) {
  return { schema: 1, product: 'MiRef', public_key_id: 'miref-release-1', published_at: 1795000000, notices };
}

function input(value) {
  const file = tempPath('notice.json');
  fs.writeFileSync(file, JSON.stringify(value));
  return file;
}

function output() {
  return tempPath('signed.json');
}

function run(args) {
  return spawnSync(process.execPath, [SCRIPT, ...args], { encoding: 'utf8' });
}

function sign(doc) {
  const file = output();
  const result = run(['sign', input(doc), KEY_FILE, file]);
  return { ...result, file };
}

function unsignedBytes(file) {
  const signed = JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.equal(typeof signed.signature, 'string', 'signature is written');
  delete signed.signature;
  return Buffer.from(JSON.stringify(signed), 'utf8');
}

test('sign reproduces the shared signing vector', () => {
  const result = sign(VECTOR);
  assert.equal(result.status, 0, result.stderr);
  const bytes = unsignedBytes(result.file);
  assert.equal(crypto.createHash('sha256').update(bytes).digest('hex'), VECTOR_SHA256);
  assert.equal(JSON.parse(fs.readFileSync(result.file, 'utf8')).signature, VECTOR_SIGNATURE);
});

test('sign converts ISO 8601 times to Unix seconds', () => {
  const doc = document([notice({ starts_at: '2026-12-05T02:00:00+07:00', expires_at: '2026-12-30T00:00:00.500Z' })]);
  doc.published_at = '2026-11-18T12:00:00Z';
  const result = sign(doc);
  assert.equal(result.status, 0, result.stderr);
  const signed = JSON.parse(fs.readFileSync(result.file, 'utf8'));
  assert.equal(signed.published_at, 1795003200);
  assert.equal(signed.notices[0].starts_at, 1796410800);
  assert.equal(signed.notices[0].expires_at, 1798588800);
});

test('sign rejects one case per rule group', () => {
  const cases = [
    ['schema', (doc) => { doc.schema = 2; }, 'schema'],
    ['product', (doc) => { doc.product = 'MiRef Studio'; }, 'product'],
    ['public key id', (doc) => { doc.public_key_id = 'other-key'; }, 'public_key_id'],
    ['non-integer number', (doc) => { doc.published_at = 1.5; }, 'published_at'],
    ['id', (doc) => { doc.notices[0].id = 'Relay Maint'; }, 'notices[0].id'],
    ['duplicate id', (doc) => { doc.notices.push({ ...doc.notices[0] }); }, 'duplicate id'],
    ['level', (doc) => { doc.notices[0].level = 'critical'; }, 'notices[0].level'],
    ['texts', (doc) => { doc.notices[0].title = { vi: 'Bảo trì relay' }; }, 'notices[0].title'],
    ['control character', (doc) => { doc.notices[0].body.en = 'Sync\u0007paused.'; }, 'control characters'],
    ['link', (doc) => { doc.notices[0].link = 'http://example.test/notice'; }, 'notices[0].link'],
    ['hostless link', (doc) => { doc.notices[0].link = 'https://'; }, 'valid https URL'],
    ['link credentials', (doc) => { doc.notices[0].link = 'https://user:pass@miref.e18.us/'; }, 'credentials'],
    ['versions', (doc) => { doc.notices[0].min_version = '1.2'; }, 'notices[0].min_version'],
    ['version over u64', (doc) => { doc.notices[0].min_version = '999999999999999999999.0.0'; }, 'u64'],
    ['times', (doc) => { doc.notices[0].expires_at = -5; }, 'notices[0].expires_at'],
    ['ISO without a zone', (doc) => { doc.notices[0].starts_at = '2026-12-05T02:00:00'; }, 'notices[0].starts_at'],
    ['count', (doc) => { doc.notices = [0, 1, 2, 3].map((i) => notice({ id: `notice-${i}` })); }, 'at most 3'],
    ['non-ASCII key', (doc) => { doc['publié'] = 1; }, 'ASCII'],
    ['already signed', (doc) => { doc.signature = 'AAAA'; }, 'already has a signature'],
  ];
  for (const [name, mutate, expected] of cases) {
    const doc = document();
    mutate(doc);
    const result = sign(doc);
    assert.equal(result.status, 1, `${name} should be rejected`);
    assert.ok(result.stderr.includes(expected), `${name}: ${result.stderr}`);
    assert.equal(fs.existsSync(result.file), false, `${name} writes no output`);
  }
});

test('versions follow the semver crate, including unbounded pre-release numbers', () => {
  // Only major/minor/patch are u64 in the semver crate; pre-release identifiers are compared as text.
  const result = sign(document([notice({ min_version: '1.2.3-99999999999999999999' })]));
  assert.equal(result.status, 0, result.stderr);
});

// Shared verbatim with `canonical_order_matches_the_publish_tool_on_unknown_fields` in
// crates/ref-core/src/notice.rs. Both serializers must produce these exact bytes.
const SHARED_CANONICAL = '{"-a":"x","0":"y","10":"a","2":"b","__proto__":1,"notices":[{"body":{"en":"Sync may pause.\\nLocal boards keep working."},"expires_at":1796000000,"id":"relay-maint-2026-12","level":"warning","starts_at":1795000000,"title":{"en":"Relay maintenance"}}],"product":"MiRef","public_key_id":"miref-release-1","published_at":1795000000,"schema":1}';

test('canonical bytes match the Rust writer on array-index and __proto__ keys', () => {
  const doc = { ...document(), '-a': 'x', 0: 'y', 10: 'a', 2: 'b' };
  // A plain assignment would set the prototype; JSON.parse (and this) create a real own property.
  Object.defineProperty(doc, '__proto__', { value: 1, enumerable: true, writable: true, configurable: true });
  const result = sign(doc);
  assert.equal(result.status, 0, result.stderr);
  const text = fs.readFileSync(result.file, 'utf8');
  // The written file is the canonical object plus `signature`, which sorts last.
  assert.ok(text.startsWith(`${SHARED_CANONICAL.slice(0, -1)},"signature":"`), text);
  // Ed25519 is deterministic, so an identical signature proves the signed bytes are identical.
  const expected = crypto.sign(null, Buffer.from(SHARED_CANONICAL, 'utf8'), KEY).toString('base64');
  assert.equal(JSON.parse(text).signature, expected);
  assert.equal(run(['verify', result.file, VECTOR_PUBLIC_KEY]).status, 0);
  assert.equal(run(['verify', result.file, VECTOR_PUBLIC_KEY]).stdout.trim(), 'valid, 1 notice(s)');
});

test('verify accepts a signed file, including an empty list, and rejects a tampered one', () => {
  const signed = sign(VECTOR);
  assert.equal(signed.status, 0, signed.stderr);
  const valid = run(['verify', signed.file, VECTOR_PUBLIC_KEY]);
  assert.equal(valid.status, 0, valid.stderr);
  assert.match(valid.stdout, /valid, 1 notice/);

  const empty = sign(document([]));
  assert.equal(empty.status, 0, empty.stderr);
  const cleared = run(['verify', empty.file, VECTOR_PUBLIC_KEY]);
  assert.equal(cleared.status, 0, cleared.stderr);
  assert.match(cleared.stdout, /valid, 0 notice/);

  const otherKey = publicKeyHex(seedKey(Buffer.alloc(32, 7)));
  const wrong = run(['verify', signed.file, otherKey]);
  assert.equal(wrong.status, 1);
  assert.match(wrong.stderr, /signature/);

  const tampered = JSON.parse(fs.readFileSync(signed.file, 'utf8'));
  tampered.notices[0].title.en = 'Tampered';
  const tamperedFile = input(tampered);
  const broken = run(['verify', tamperedFile, VECTOR_PUBLIC_KEY]);
  assert.equal(broken.status, 1);
  assert.match(broken.stderr, /signature/);

  // A file with a good signature but a rule violation (four notices) is still refused.
  const tooMany = JSON.parse(fs.readFileSync(signed.file, 'utf8'));
  delete tooMany.signature;
  for (let i = 0; i < 3; i += 1) tooMany.notices.push({ ...tooMany.notices[0], id: `extra-${i}` });
  tooMany.signature = crypto.sign(null, Buffer.from(JSON.stringify(tooMany)), KEY).toString('base64');
  const invalid = run(['verify', input(tooMany), VECTOR_PUBLIC_KEY]);
  assert.equal(invalid.status, 1);
  assert.match(invalid.stderr, /at most 3/);
});

test('signing errors never print the key path', () => {
  const file = input(document());
  for (const key of [tempPath('missing-key.pem'), input('not a key')]) {
    const result = run(['sign', file, key, output()]);
    assert.equal(result.status, 1);
    assert.ok(!result.stderr.includes(key), `key path leaked: ${result.stderr}`);
    assert.match(result.stderr, /signing key/);
  }
});

test('verify rejects a re-padded base64 signature and a missing published_at', () => {
  const signed = sign(VECTOR);
  assert.equal(signed.status, 0, signed.stderr);
  const doc = JSON.parse(fs.readFileSync(signed.file, 'utf8'));

  // Changing the 86th character only flips padding bits, so the decoded 64 bytes are unchanged.
  const rePadded = { ...doc, signature: `${doc.signature.slice(0, -3)}R==` };
  assert.ok(Buffer.from(rePadded.signature, 'base64').equals(Buffer.from(doc.signature, 'base64')));
  const padded = run(['verify', input(rePadded), VECTOR_PUBLIC_KEY]);
  assert.equal(padded.status, 1);
  assert.match(padded.stderr, /canonical base64/);

  // Every document carries published_at, even though `sign` defaults an absent one to now.
  const missing = { ...doc };
  delete missing.published_at;
  delete missing.signature;
  missing.signature = crypto.sign(null, Buffer.from(JSON.stringify(missing)), KEY).toString('base64');
  const unsigned = run(['verify', input(missing), VECTOR_PUBLIC_KEY]);
  assert.equal(unsigned.status, 1);
  assert.match(unsigned.stderr, /published_at/);
});

test('verify authenticates before it applies field rules', () => {
  const signed = sign(VECTOR);
  assert.equal(signed.status, 0, signed.stderr);
  const doc = JSON.parse(fs.readFileSync(signed.file, 'utf8'));
  // Both a tool-only rule (non-integer number) and a document rule (four notices) are violated, but
  // the file is no longer signed: the app rejects it on the signature, and so must the tool.
  doc.published_at = 1.5;
  doc.notices.push({ ...doc.notices[0], id: 'extra' });
  const result = run(['verify', input(doc), VECTOR_PUBLIC_KEY]);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /signature/);
  assert.doesNotMatch(result.stderr, /integer|at most 3/);
});

