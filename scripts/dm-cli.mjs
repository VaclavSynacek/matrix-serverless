// Minimal Matrix client for the disposable DM fixture; no AWS credentials required.
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

const [base, user, passwordFile] = process.argv.slice(2);
const url = new URL(base);
if (!['alice', 'bob'].includes(user) || !passwordFile ||
    !(url.protocol === 'https:' || (url.protocol === 'http:' && url.hostname === '127.0.0.1'))) {
  throw Error('Usage: node scripts/dm-cli.mjs <https-origin> <alice|bob> <password-file>');
}
const shutdown = new AbortController();
let token;
async function call(route, method = 'GET', body) {
  const res = await fetch(`${url.origin}/_matrix/client/v3${route}`, {
    method, redirect: 'error', signal: AbortSignal.any([shutdown.signal, AbortSignal.timeout(15000)]),
    headers: { ...(token && { authorization: `Bearer ${token}` }), ...(body && { 'content-type': 'application/json' }) },
    body: body && JSON.stringify(body),
  });
  if (!res.ok) throw Error(`Matrix request failed: HTTP ${res.status}`);
  return res.json();
}
const session = await call('/login', 'POST', {
  type: 'm.login.password', identifier: { type: 'm.id.user', user }, password: await readFile(passwordFile, 'utf8'),
});
token = session.access_token;
let snapshot = await call('/sync');
const rooms = Object.keys(snapshot.rooms?.join ?? {});
if (rooms.length !== 1) throw Error('Expected exactly one joined test room');
const room = rooms[0];
console.log(`${session.user_id} connected to ${url.origin}\n${room}\nTest data only. Type a message and press Enter; Ctrl-C exits.`);
const input = createInterface({ input: process.stdin, output: process.stdout, terminal: true });
input.on('close', () => shutdown.abort());
input.on('SIGINT', () => input.close());
let sends = Promise.resolve();
input.on('line', body => {
  if (!body.trim()) return;
  const txn = randomUUID();
  sends = sends.then(() => call(`/rooms/${encodeURIComponent(room)}/send/m.room.message/${txn}`, 'PUT', { msgtype: 'm.text', body }))
    .catch(error => { if (!shutdown.signal.aborted) console.error(error.message); });
});
const clean = value => String(value).replace(/[\p{Cc}\p{Cf}]/gu, ' ');
while (!shutdown.signal.aborted) {
  for (const event of snapshot.rooms?.join?.[room]?.timeline?.events ?? []) {
    if (event.type === 'm.room.message') console.log(`${clean(event.sender)}: ${clean(event.content.body)}`);
  }
  const cursor = snapshot.next_batch;
  for (;;) {
    try { snapshot = await call(`/sync?since=${encodeURIComponent(cursor)}&timeout=5000`); break; }
    catch (error) {
      if (shutdown.signal.aborted) break;
      console.error(error.message);
      await sleep(1500);
    }
  }
}
await sends;
