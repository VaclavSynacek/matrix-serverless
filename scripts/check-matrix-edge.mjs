// Read-only smoke test for a staging or family Matrix origin, with no credentials.
import assert from 'node:assert/strict';

const [publicUrl, directUrl, extra] = process.argv.slice(2);
if (!publicUrl || extra) throw Error('Usage: node scripts/check-matrix-edge.mjs <public HTTPS origin> [direct HTTPS origin]');
function origin(value) {
  const parsed = new URL(value);
  assert.equal(parsed.protocol, 'https:');
  assert.equal(parsed.href, `${parsed.origin}/`, 'Use an origin without credentials, path, query or fragment');
  return parsed.origin;
}
const base = origin(publicUrl);
const direct = directUrl ? origin(directUrl) : null;
assert.notEqual(base, direct);
const request = (url, init) => fetch(url, {...init, redirect:'error', signal:AbortSignal.timeout(15000)});
const [health, discovery, versions, login, unauthorized] = await Promise.all([
  request(`${base}/health/live`),
  request(`${base}/.well-known/matrix/client`),
  request(`${base}/_matrix/client/versions`),
  request(`${base}/_matrix/client/v3/login`),
  request(`${base}/_matrix/client/v3/sync?timeout=0`),
]);
assert.equal(health.status, 200);
assert.equal(await health.text(), 'native-rust-listener');
assert.equal(discovery.status, 200);
assert.equal((await discovery.json())['m.homeserver']?.base_url, base);
assert.equal(versions.status, 200);
assert.ok((await versions.json()).versions?.includes('v1.1'));
assert.equal(login.status, 200);
assert.ok((await login.json()).flows?.some(flow=>flow.type==='m.login.password'));
assert.equal(unauthorized.status, 401);
await unauthorized.body?.cancel();
if (direct) {
  const response = await request(`${direct}/health/live`);
  assert.equal(response.status, 403, 'The unsigned direct Lambda origin must not be accessible');
  await response.body?.cancel();
}
console.log(`PASS: Matrix discovery, health, login flow and anonymous sync denial${direct ? '; direct origin denied' : ''}`);
