import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';

const [base, path] = process.argv.slice(2);
const url = new URL(base);
assert.equal(url.protocol, 'https:');
assert.ok(url.hostname.endsWith('.cloudfront.net'));
const room = `!dm-fixture:${url.hostname}`;
const roomPath = `/rooms/${encodeURIComponent(room)}`;
const request = async (route, { token, body, status = 200, method = 'GET' } = {}) => {
  const response = await fetch(`${url.origin}/_matrix/client/v3${route}`, {
    method, redirect: 'error', signal: AbortSignal.timeout(15000),
    headers: { ...(token && { authorization: `Bearer ${token}` }), ...(body && { 'content-type': 'application/json' }) },
    body: body && JSON.stringify(body),
  });
  assert.equal(response.status, status, `${method} ${route.split('?')[0]}`);
  return response.json();
};
const login = async user => {
  const password = await readFile(`${path}/${user}/password`, 'utf8');
  const result = await request('/login', { method: 'POST', body: { type: 'm.login.password', identifier: { type: 'm.id.user', user }, password } });
  assert.equal(result.user_id, `@${user}:${url.hostname}`);
  return result.access_token;
};
await request('/sync', { status: 401 });
const [alice, bob] = await Promise.all([login('alice'), login('bob')]);
const sync = (token, since) => request(`/sync${since ? `?since=${encodeURIComponent(since)}&timeout=5000` : ''}`, { token });
const [aliceInitial, bobInitial] = await Promise.all([sync(alice), sync(bob)]);
for (const initial of [aliceInitial, bobInitial]) {
  assert.equal(initial.rooms.join[room].state.events.filter(event => event.type === 'm.room.member').length, 2);
}
const run = randomUUID();
const messageA = `staging ${run}: Alice to Bob`;
const messageB = `staging ${run}: Bob to Alice`;
const send = (token, id, body) => request(`${roomPath}/send/m.room.message/${id}`, { token, body: { msgtype: 'm.text', body }, method: 'PUT' });
const [sent, retried] = await Promise.all([send(alice, run, messageA), send(alice, run, messageA)]);
assert.equal(sent.event_id, retried.event_id);
const bobResult = await sync(bob, bobInitial.next_batch);
assert.equal(bobResult.rooms.join[room].timeline.events.filter(event => event.content.body === messageA).length, 1);
await send(bob, run, messageB);
const aliceResult = await sync(alice, aliceInitial.next_batch);
assert.equal(aliceResult.rooms.join[room].timeline.events.filter(event => event.content.body === messageB).length, 1);
console.log('PASS: staging password login, private room, two-way Matrix send and sync, concurrent retry idempotency');
