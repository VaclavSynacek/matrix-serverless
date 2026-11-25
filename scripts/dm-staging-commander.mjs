import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { resolve } from 'node:path';

const [origin, profiles, mode] = process.argv.slice(2);
const encrypted = mode === '--encrypted';
assert.ok(mode === undefined || encrypted, 'Use --encrypted for the encrypted staging fixture');
const url = new URL(origin);
assert.equal(url.protocol, 'https:');
assert.ok(url.hostname.endsWith('.cloudfront.net'));
const room = `!dm-${encrypted ? 'encrypted-' : ''}fixture:${url.hostname}`;
const client = resolve('scripts/client-deps/matrix-commander-rs-0.13.0/matrix-commander-rs');
const work = await mkdtemp(resolve('artifacts/staging-commander-'));
const argv = (user, ...rest) => [client, '--credentials', `${work}/${user}.json`, '--store', `${work}/${user}-store`, ...rest];
const quote = arg => "'" + arg.replaceAll("'", "'\\''") + "'";
const env = { PATH: process.env.PATH, HOME: work, TERM: 'dumb' };
async function login(user) {
  const password = await readFile(`${profiles}/${user}/password`, 'utf8');
  const command = argv(user,'--login','password','--homeserver',url.origin,'--user-login',`@${user}:${url.hostname}`,'--device','staging-interop','--room-default',room);
  await new Promise((done, fail) => {
    // rpassword uses a controlling terminal. Wait for its prompt and do not log the PTY stream.
    const child = spawn('script', ['-q','-e','--echo','never','-c',command.map(quote).join(' '),'/dev/null'], {env, stdio:['pipe','pipe','ignore'], signal:AbortSignal.timeout(35000)});
    let recent = '';
    let sent = false;
    child.stdin.on('error', () => {});
    child.on('error', fail);
    child.stdout.on('data', chunk => {
      if (sent) return;
      recent = (recent + chunk.toString()).slice(-1024);
      if (recent.includes('Enter Matrix password for this user:')) {
        sent = true;
        child.stdin.write(password + '\n');
      }
    });
    child.on('close', code => {
      child.stdin.end();
      if (code === 0 && sent) done();
      else fail(Error(`Upstream client login failed for ${user} (exit ${code})`));
    });
  });
}
function run(user, ...args) {
  const [binary, ...rest] = argv(user,...args);
  try { return execFileSync(binary,rest,{env,encoding:'utf8',timeout:35000,stdio:['ignore','pipe','pipe']}); }
  catch (error) { throw Error(`Upstream client action failed for ${user} (${error.code ?? error.status})`); }
}
try {
  for (const user of ['alice','bob']) await login(user);
  if (encrypted) run('bob','--listen','once');
  const markers = [];
  for (const [sender, receiver] of [['alice','bob'],['bob','alice']]) {
    const marker = `Upstream Matrix client ${sender}: ${randomUUID()}`;
    markers.push(marker);
    run(sender,'--message',marker);
    if (encrypted) run(receiver,'--listen','once');
    assert.ok(run(receiver,'--listen','tail','--tail','15').includes(marker), `${receiver} missed ${sender}'s message`);
  }
  if (encrypted) {
    const auth = await fetch(`${url.origin}/_matrix/client/v3/login`, {
      method:'POST', redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':'application/json'},
      body:JSON.stringify({type:'m.login.password',identifier:{type:'m.id.user',user:'alice'},password:await readFile(`${profiles}/alice/password`,'utf8')}),
    });
    assert.equal(auth.status,200);
    const {access_token: token} = await auth.json();
    const headers = {authorization:`Bearer ${token}`,'content-type':'application/json'};
    const plainly = await fetch(`${url.origin}/_matrix/client/v3/rooms/${encodeURIComponent(room)}/send/m.room.message/${randomUUID()}`, {
      method:'PUT', redirect:'error', signal:AbortSignal.timeout(15000), headers,
      body:JSON.stringify({msgtype:'m.text',body:'plaintext negative test'}),
    });
    assert.equal(plainly.status,400,'The encrypted room must reject plaintext');
    const raw = await fetch(`${url.origin}/_matrix/client/v3/sync`, {redirect:'error',signal:AbortSignal.timeout(15000),headers});
    assert.equal(raw.status,200);
    const events = (await raw.json()).rooms.join[room].timeline.events;
    assert.ok(events.length >= 2 && events.every(e => e.type === 'm.room.encrypted' && typeof e.content.ciphertext === 'string'));
    assert.ok(markers.every(marker => !JSON.stringify(events).includes(marker)));
    console.log('PASS: raw staging sync exposes ciphertext only, and rejects plaintext sends');
  }
  console.log('PASS: unmodified matrix-commander-rs 0.13.0 logged in and exchanged messages both ways against staging' + (encrypted ? ' with encryption' : ''));
} finally { await rm(work,{recursive:true,force:true}); }
