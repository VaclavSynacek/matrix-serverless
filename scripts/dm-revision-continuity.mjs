import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';

const [mode, origin, profiles, scenario, leg='revision-continuity', extra] = process.argv.slice(2);
assert.ok(!extra && [undefined,'--managed','--managed-local'].includes(scenario));
assert.match(leg,/^[a-z][a-z0-9-]{0,63}$/,'Use one simple checkpoint name per switch');
const local = scenario==='--managed-local';
const managed = local || scenario==='--managed';
const url = new URL(origin);
assert.equal(url.href,`${url.origin}/`);
if (local) assert.equal(url.origin,'http://127.0.0.1:31988');
else assert.ok(url.protocol==='https:' && /^[-a-z0-9]+\.cloudfront\.net$/.test(url.hostname));
const server = local ? 'localhost' : url.hostname;
const fixture = `!dm-fixture:${server}`;
const roomPath = room => `/rooms/${encodeURIComponent(room)}`;
const users = managed && !local ? ['charlie','delta'] : ['alice','bob'];
const checkpoint = `${profiles}/${leg}.json`;
async function call(path, { token, method = 'GET', body, prefix='/_matrix/client/v3' } = {}) {
  const response = await fetch(`${url.origin}${prefix}${path}`, {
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
async function slide(token,room,pos) {
  const query=pos ? `?pos=${encodeURIComponent(pos)}` : '';
  return call(`/org.matrix.simplified_msc3575/sync${query}`,{prefix:'/_matrix/client/unstable',method:'POST',token,
    body:{conn_id:'revision-check',room_subscriptions:{[room]:{timeline_limit:10,required_state:[['m.room.encryption','']]}},extensions:{e2ee:{enabled:true}}}});
}
if (mode === 'before') {
  const [sender,receiver] = await Promise.all(users.map(login));
  let room = fixture;
  if (managed) {
    room = (await call('/createRoom',{method:'POST',token:sender,body:{name:'Disposable revision continuity test',invite:[`@${users[1]}:${server}`]}})).room_id;
    await call(`/join/${encodeURIComponent(room)}`,{method:'POST',token:receiver,body:{}});
  }
  const { next_batch: cursor } = await call('/sync', { token: receiver });
  const slidingCursor = managed ? (await slide(receiver,room)).pos : undefined;
  if (managed) assert.ok(slidingCursor,'Expected a signed Sliding Sync position');
  const txn = randomUUID();
  // This checks persistence of opaque ciphertext. Real Megolm is tested by the upstream CLI.
  const kind = managed ? 'm.room.encrypted' : 'm.room.message';
  const marker = managed ? txn : `Revision continuity test ${txn}`;
  const body = managed ? {algorithm:'m.megolm.v1.aes-sha2',session_id:'rollout-test',ciphertext:marker} : {msgtype:'m.text',body:marker};
  const { event_id: eventId } = await call(`${roomPath(room)}/send/${kind}/${txn}`, {token:sender,method:'PUT',body});
  await writeFile(checkpoint, JSON.stringify({origin:url.origin,receiver,cursor,slidingCursor,marker,eventId,room,managed}), {mode:0o600,flag:'wx'});
  console.log('Captured a pre-rollout session, cursor and committed test message.');
} else if (mode === 'after') {
  const saved = JSON.parse(await readFile(checkpoint, 'utf8'));
  assert.equal(saved.origin, url.origin);
  assert.equal(Boolean(saved.managed),managed);
  const token = saved.receiver ?? saved.bob;
  const room = saved.room ?? fixture;
  const who = await call('/account/whoami', {token});
  assert.equal(who.user_id, `@${users[1]}:${server}`);
  const sync = await call(`/sync?since=${encodeURIComponent(saved.cursor)}`, {token});
  const history = await call(`${roomPath(room)}/messages?dir=b&limit=50`, {token});
  const field = managed ? 'ciphertext' : 'body';
  const timelines=[sync.rooms.join[room].timeline.events,history.chunk];
  if (managed) {
    assert.ok(saved.slidingCursor,'Managed continuity requires a fresh checkpoint with both sync cursors');
    const resumed=await slide(token,room,saved.slidingCursor);
    timelines.push(resumed.rooms[room].timeline);
    assert.ok(resumed.pos && resumed.pos!==saved.slidingCursor,'Sliding Sync must advance');
    const settled=await slide(token,room,resumed.pos);
    assert.ok(!settled.rooms[room]?.timeline?.some(event=>event.event_id===saved.eventId),'Sliding Sync must not replay a consumed event');
  }
  for (const events of timelines) {
    const matches=events.filter(event=>event.event_id===saved.eventId);
    assert.equal(matches.length,1);
    assert.equal(matches[0].content[field],saved.marker);
  }
  const settled=await call(`/sync?since=${encodeURIComponent(sync.next_batch)}`,{token});
  assert.ok(!settled.rooms.join[room]?.timeline?.events?.some(event=>event.event_id===saved.eventId),'Classic sync must not replay a consumed event');
  console.log(`PASS: pre-rollout login token, ${saved.slidingCursor?'classic and Sliding Sync cursors':'classic sync cursor'}, and committed message survived the revision switch without replay`);
} else throw Error('Specify before or after');
