import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';

const [mode, origin, profiles] = process.argv.slice(2);
const url = new URL(origin);
assert.equal(url.protocol, 'https:');
assert.ok(url.hostname.endsWith('.cloudfront.net'));
const room = `!dm-fixture:${url.hostname}`;
const roomPath = `/rooms/${encodeURIComponent(room)}`;
const checkpoint = `${profiles}/revision-continuity.json`;
async function call(path, { token, method = 'GET', body } = {}) {
  const response = await fetch(`${url.origin}/_matrix/client/v3${path}`, {
    method, redirect: 'error', signal: AbortSignal.timeout(15000),
    headers: { ...(token && { authorization: `Bearer ${token}` }), ...(body && { 'content-type': 'application/json' }) },
    body: body && JSON.stringify(body),
  });
  assert.equal(response.status, 200, `${method} ${path.split('?')[0]}`);
  return response.json();
}
async function login(user) {
  const password = await readFile(`${profiles}/${user}/password`, 'utf8');
  const response = await call('/login', {method:'POST', body:{type:'m.login.password', identifier:{type:'m.id.user',user},password}});
  return response.access_token;
}
if (mode === 'before') {
  const bob = await login('bob');
  const { next_batch: cursor } = await call('/sync', { token: bob });
  const alice = await login('alice');
  const txn = randomUUID();
  const marker = `Revision continuity test ${txn}`;
  const { event_id: eventId } = await call(`${roomPath}/send/m.room.message/${txn}`, {token:alice, method:'PUT', body:{msgtype:'m.text',body:marker}});
  await writeFile(checkpoint, JSON.stringify({ origin:url.origin, bob, cursor, marker, eventId }), { mode:0o600, flag:'wx' });
  console.log('Captured a pre-rollout session, cursor and committed test message.');
} else if (mode === 'after') {
  const saved = JSON.parse(await readFile(checkpoint, 'utf8'));
  assert.equal(saved.origin, url.origin);
  const who = await call('/account/whoami', { token:saved.bob });
  assert.equal(who.user_id, `@bob:${url.hostname}`);
  const sync = await call(`/sync?since=${encodeURIComponent(saved.cursor)}`, { token:saved.bob });
  const history = await call(`${roomPath}/messages?dir=b&limit=50`, { token:saved.bob });
  for (const events of [sync.rooms.join[room].timeline.events, history.chunk]) {
    assert.equal(events.filter(e => e.event_id === saved.eventId && e.content.body === saved.marker).length, 1);
  }
  console.log('PASS: pre-rollout login token, sync cursor and committed message survived the revision switch');
} else throw Error('Specify before or after');
