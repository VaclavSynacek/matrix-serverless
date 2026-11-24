// Generates local, disposable credentials. OpenTofu receives only Argon2id verifiers.
import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const url = new URL(process.argv[2]);
if (url.protocol !== 'https:' || url.origin + '/' !== url.href || !url.hostname.endsWith('.cloudfront.net')) {
  throw Error('Expected a disposable HTTPS CloudFront origin');
}
process.umask(0o077);
mkdirSync('artifacts', { recursive: true });
const path = mkdtempSync(resolve('artifacts/dm-staging-'));
const hashes = {};
for (const user of ['alice', 'bob']) {
  const profile = `${path}/${user}`;
  mkdirSync(`${profile}/iamb`, { recursive: true });
  const password = randomBytes(32).toString('base64url');
  const passwordPath = `${profile}/password`;
  writeFileSync(passwordPath, password, { flag: 'wx' });
  hashes[user] = execFileSync('target/debug/examples/dm_password_hash', { input: password, encoding: 'utf8' }).trim();
  writeFileSync(`${profile}/iamb/config.toml`, `[profiles.default]\nuser_id = "@${user}:${url.hostname}"\nurl = "${url.origin}"\npassword_file = ${JSON.stringify(passwordPath)}\n`, { flag: 'wx' });
}
writeFileSync(`${path}/staging.tfvars.json`, JSON.stringify({dm_test_server_name: url.hostname, dm_test_password_hashes: hashes}), { flag: 'wx' });
console.log(path);
