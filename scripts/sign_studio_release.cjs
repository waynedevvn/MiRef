// Usage: node scripts/sign_studio_release.cjs PLATFORM VERSION BUILD ARCHIVE KEY_PEM OUTPUT
// MIREF_SIGN_ORDER=beta4 signs the key order the gpui app 0.2.0 Beta 4 checks (sorted keys with the
// last key moved into `signature`'s place); the feed serves that copy to Beta 4 so it can update.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

try {
  const [platform, version, buildText, archive, keyFile, output, ...extra] = process.argv.slice(2);
  const semver = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
  const match = typeof version === 'string' && version.match(semver);
  if (extra.length || !output || !['macos-universal', 'windows-x86_64'].includes(platform)
      || !match || (match[4] && match[4].split('.').some(v => /^\d+$/.test(v) && v.length > 1 && v[0] === '0'))
      || !/^[1-9]\d*$/.test(buildText) || !Number.isSafeInteger(Number(buildText))) throw new Error('Invalid release arguments');
  const filename = path.basename(archive);
  if (!/^[A-Za-z0-9._-]+$/.test(filename)
      || !filename.endsWith(platform === 'macos-universal' ? '.dmg' : '.zip')) throw new Error('Invalid archive filename');
  const bytes = fs.readFileSync(archive);
  if (!bytes.length || bytes.length > 256 * 1024 * 1024) throw new Error('Invalid archive size');
  const key = crypto.createPrivateKey(fs.readFileSync(keyFile));
  if (key.asymmetricKeyType !== 'ed25519') throw new Error('Expected Ed25519 release key');
  const manifest = {
    schema: 1, product: 'MiRef Studio', platform, version, build: Number(buildText),
    published_at: new Date().toISOString(),
    url: `https://miref.e18.us/releases/${filename}`, size: bytes.length,
    sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
    public_key_id: 'miref-release-1',
    changelog_url: `https://miref.e18.us/releases/${version}/changelog.md`,
  };
  const keys = Object.keys(manifest).sort();
  if (process.env.MIREF_SIGN_ORDER === 'beta4') {
    const all = [...keys, 'signature'].sort();
    const i = all.indexOf('signature');
    const last = all.pop();
    if (last !== 'signature') all[i] = last;
    keys.splice(0, keys.length, ...all);
  }
  const sorted = Object.fromEntries(keys.map(key => [key, manifest[key]]));
  manifest.signature = crypto.sign(null, Buffer.from(JSON.stringify(sorted)), key).toString('base64');
  const temporary = `${output}.${crypto.randomBytes(8).toString('hex')}.tmp`;
  try {
    fs.writeFileSync(temporary, `${JSON.stringify(manifest)}\n`, { flag: 'wx' });
    fs.renameSync(temporary, output);
  } finally { fs.rmSync(temporary, { force: true }); }
} catch {
  // Filesystem and crypto errors can contain the private key path. Do not echo it.
  console.error('Studio release manifest failed. Check arguments and local input files.');
  process.exitCode = 1;
}
