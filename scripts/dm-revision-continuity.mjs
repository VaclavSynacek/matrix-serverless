import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';

const [mode, origin, profiles, scenario] = process.argv.slice(2);
assert.ok(scenario===undefined || scenario==='--managed');
const managed = scenario==='--managed';
const url = new URL(origin);
assert.equal(url.protocol, 'https:');
assert.ok(url.hostname.endsWith('.cloudfront.net'));
const fixture = `!dm-fixture:${url.hostname}`;
const roomPath = room => `/rooms/${encodeURIComponent(room)}`;
const users = managed ? ['charlie','delta'] : ['alice','bob'];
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
  const [sender,receiver] = await Promise.all(users.map(login));
  let room = fixture;
  if (managed) {
    room = (await call('/createRoom',{method:'POST',token:sender,body:{name:'Disposable revision continuity test',invite:[`@${users[1]}:${url.hostname}`]}})).room_id;
    await call(`/join/${encodeURIComponent(room)}`,{method:'POST',token:receiver,body:{}});
  }
  const { next_batch: cursor } = await call('/sync', { token: receiver });
  const txn = randomUUID();
  // This checks persistence of opaque ciphertext. Real Megolm is tested by the upstream CLI.
  const kind = managed ? 'm.room.encrypted' : 'm.room.message';
  const marker = managed ? txn : `Revision continuity test ${txn}`;
  const body = managed ? {algorithm:'m.megolm.v1.aes-sha2',session_id:'rollout-test',ciphertext:marker} : {msgtype:'m.text',body:marker};
  const { event_id: eventId } = await call(`${roomPath(room)}/send/${kind}/${txn}`, {token:sender,method:'PUT',body});
  await writeFile(checkpoint, JSON.stringify({origin:url.origin,receiver,cursor,marker,eventId,room,managed}), {mode:0o600,flag:'wx'});
  console.log('Captured a pre-rollout session, cursor and committed test message.');
} else if (mode === 'after') {
  const saved = JSON.parse(await readFile(checkpoint, 'utf8'));
  assert.equal(saved.origin, url.origin);
  assert.equal(Boolean(saved.managed),managed);
  const token = saved.receiver ?? saved.bob;
  const room = saved.room ?? fixture;
  const who = await call('/account/whoami', {token});
  assert.equal(who.user_id, `@${users[1]}:${url.hostname}`);
  const sync = await call(`/sync?since=${encodeURIComponent(saved.cursor)}`, {token});
  const history = await call(`${roomPath(room)}/messages?dir=b&limit=50`, {token});
  const field = managed ? 'ciphertext' : 'body';
  for (const events of [sync.rooms.join[room].timeline.events,history.chunk]) {
    assert.equal(events.filter(e => e.event_id===saved.eventId && e.content[field]===saved.marker).length,1);
  }
  console.log('PASS: pre-rollout login token, sync cursor and committed message survived the revision switch');
} else throw Error('Specify before or after');
