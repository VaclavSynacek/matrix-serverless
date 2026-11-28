import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { resolve } from 'node:path';

const [origin, profiles, mode, extra] = process.argv.slice(2);
const createdRoom = mode === '--created-room';
const encrypted = mode === '--encrypted' || createdRoom;
assert.ok(!extra && (mode === undefined || encrypted), 'Use --encrypted or --created-room for encrypted staging');
const url = new URL(origin);
assert.equal(url.protocol, 'https:');
assert.ok(url.hostname.endsWith('.cloudfront.net'));
let room = `!dm-${encrypted ? 'encrypted-' : ''}fixture:${url.hostname}`;
const users = createdRoom ? ['charlie','delta'] : ['alice','bob'];
const client = resolve('scripts/client-deps/matrix-commander-rs-0.13.0/matrix-commander-rs');
const work = await mkdtemp(resolve('artifacts/staging-commander-'));
const argv = (user, ...rest) => [client, '--credentials', `${work}/${user}.json`, '--store', `${work}/${user}-store`, ...rest];
const quote = arg => "'" + arg.replaceAll("'", "'\\''") + "'";
const env = { PATH: process.env.PATH, HOME: work, TERM: 'dumb' };
async function login(user, profile=user) {
  const password = await readFile(`${profiles}/${user}/password`, 'utf8');
  const command = argv(profile,'--login','password','--homeserver',url.origin,'--user-login',`@${user}:${url.hostname}`,'--device','staging-interop','--room-default',room);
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
async function matrix(path,{method='GET',token,body,status=200}={}) {
  const response = await fetch(`${url.origin}/_matrix/client/v3${path}`,{method,redirect:'error',signal:AbortSignal.timeout(15000),
    headers:{...(token && {authorization:`Bearer ${token}`}),...(body && {'content-type':'application/json'})}, body:body && JSON.stringify(body)});
  assert.equal(response.status,status,`${method} ${path.split('?')[0]}`);
  return response.json();
}
async function tokenFor(user) {
  const {access_token} = await matrix('/login',{method:'POST',body:{type:'m.login.password',identifier:{type:'m.id.user',user},password:await readFile(`${profiles}/${user}/password`,'utf8')}});
  return access_token;
}
try {
  if (createdRoom) {
    const [creator,guest] = await Promise.all(users.map(tokenFor));
    const id = (await matrix('/createRoom',{method:'POST',token:creator,body:{name:'Disposable staged private room'}})).room_id;
    await matrix(`/join/${encodeURIComponent(id)}`,{method:'POST',token:guest,status:403,body:{}});
    await matrix(`/rooms/${encodeURIComponent(id)}/invite`,{method:'POST',token:creator,body:{user_id:`@${users[1]}:${url.hostname}`}});
    assert.ok((await matrix('/sync',{token:guest})).rooms.invite[id]);
    await matrix(`/join/${encodeURIComponent(id)}`,{method:'POST',token:guest,body:{}});
    room = id;
    console.log('PASS: managed accounts, private-room creation, visible invite and invite-only join');
  }
  for (const user of users) await login(user);
  if (encrypted) run(users[1],'--listen','once');
  const markers = [];
  for (const [sender, receiver] of [users,[...users].reverse()]) {
    const marker = `Upstream Matrix client ${sender}: ${randomUUID()}`;
    markers.push(marker);
    run(sender,'--message',marker);
    if (encrypted) run(receiver,'--listen','once');
    assert.ok(run(receiver,'--listen','tail','--tail','15').includes(marker), `${receiver} missed ${sender}'s message`);
  }
  if (encrypted) {
    const token = await tokenFor(users[0]);
    const headers = {authorization:`Bearer ${token}`,'content-type':'application/json'};
    const plainly = await fetch(`${url.origin}/_matrix/client/v3/rooms/${encodeURIComponent(room)}/send/m.room.message/${randomUUID()}`, {
      method:'PUT', redirect:'error', signal:AbortSignal.timeout(15000), headers,
      body:JSON.stringify({msgtype:'m.text',body:'plaintext negative test'}),
    });
    assert.equal(plainly.status,400,'The encrypted room must reject plaintext');
    const raw = await fetch(`${url.origin}/_matrix/client/v3/sync`, {redirect:'error',signal:AbortSignal.timeout(15000),headers});
    assert.equal(raw.status,200);
    const events = (await raw.json()).rooms.join[room].timeline.events.filter(event=>event.type!=='m.room.member');
    assert.ok(events.length >= 2 && events.every(e => e.type === 'm.room.encrypted' && typeof e.content.ciphertext === 'string'));
    assert.ok(markers.every(marker => !JSON.stringify(events).includes(marker)));
    console.log('PASS: raw staging sync exposes ciphertext only, and rejects plaintext sends');
  }
  if (createdRoom && process.env.DM_TEST_REVOCATION === '1') {
    const user = users[1];
    const profile = `${user}-lost`;
    await login(user,profile);
    const credentials = async profile => JSON.parse(await readFile(`${work}/${profile}.json`,'utf8'));
    const [kept,lost] = await Promise.all([credentials(user),credentials(profile)]);
    assert.ok(kept.access_token && lost.access_token && lost.device_id && kept.device_id!==lost.device_id);
    assert.ok((await matrix('/sync',{token:lost.access_token})).rooms.join[room]);
    const path = `/devices/${encodeURIComponent(lost.device_id)}`;
    const revoke = (token,body,status) => matrix(path,{method:'DELETE',token,body,status});
    const challenge = await revoke(kept.access_token,{},401);
    assert.deepEqual(challenge.flows,[{stages:['m.login.password']}]);
    const auth={type:'m.login.password',session:challenge.session,identifier:{type:'m.id.user',user},password:await readFile(`${profiles}/${user}/password`,'utf8')};
    await revoke(lost.access_token,{auth},401);
    await revoke(kept.access_token,{auth},200);
    assert.equal((await matrix('/sync',{token:lost.access_token,status:401})).errcode,'M_UNKNOWN_TOKEN');
    assert.ok(!(await matrix('/devices',{token:kept.access_token})).devices.some(device=>device.device_id===lost.device_id));
    const marker=`Message after device revocation: ${randomUUID()}`;
    run(users[0],'--message',marker);
    run(user,'--listen','once');
    assert.ok(run(user,'--listen','tail','--tail','15').includes(marker));
    console.log('PASS: selected stock-client device lost sync access; surviving device decrypted a fresh message');
  }
  if (createdRoom && process.env.DM_TEST_MODERATION === '1') {
    const [creator,guest] = await Promise.all(users.map(tokenFor));
    const roomPath = `/rooms/${encodeURIComponent(room)}`;
    const target = {user_id:`@${users[1]}:${url.hostname}`};
    const act = (verb,token,body={},status=200) => matrix(`${roomPath}/${verb}`,{method:'POST',token,body,status});
    await act('kick',creator,target);
    await matrix(`${roomPath}/messages?dir=b`,{token:guest,status:403});
    await act('ban',creator,target);
    await act('join',guest,{},403);
    await act('invite',creator,target,403);
    await act('unban',creator,target);
    await act('invite',creator,target);
    await act('join',guest);
    await act('leave',guest);
    assert.equal((await matrix('/sync',{token:guest})).rooms.leave[room].timeline.events[0].content.membership,'leave');
    console.log('PASS: staged kick, ban, unban, re-invite, leave and history access enforcement');
  }
  console.log('PASS: unmodified matrix-commander-rs 0.13.0 logged in and exchanged messages both ways against staging' + (encrypted ? ' with encryption' : ''));
} finally { await rm(work,{recursive:true,force:true}); }
