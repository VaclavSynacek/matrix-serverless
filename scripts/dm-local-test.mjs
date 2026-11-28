import assert from 'node:assert/strict';
import { spawn, spawnSync, execFileSync } from 'node:child_process';
import { createCipheriv, createDecipheriv, createHash, generateKeyPairSync, randomBytes, sign } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

const localAws = { ...process.env, AWS_ACCESS_KEY_ID: 'local', AWS_SECRET_ACCESS_KEY: 'local', AWS_SESSION_TOKEN: '', AWS_REGION: 'us-east-1', AWS_DEFAULT_REGION: 'us-east-1', AWS_EC2_METADATA_DISABLED: 'true', AWS_ENDPOINT_URL: 'http://127.0.0.1:38080' };
let table = 'matrix-test';
const serverName = 'localhost';
const base = 'http://127.0.0.1:31988';
const api = '/_matrix/client/v3';
const aws = (...args) => execFileSync('aws', ['--endpoint-url', localAws.AWS_ENDPOINT_URL, 'dynamodb', ...args], { env: localAws, stdio: ['ignore', 'pipe', 'pipe'] });
const container = `matrix-dm-test-${process.pid}`;
const mediaContainer = `${container}-media`;
const testMedia = process.argv.includes('--media');
const s3Endpoint = 'http://127.0.0.1:38082';
const mediaBucket = 'matrix-test-media';
let server;
let profiles;
const interactive = process.argv.includes('--interactive');
const androidOnly = process.argv.includes('--android-fixture-only');
if (androidOnly && !['--interactive','--element','--advertise-sliding'].every(flag=>process.argv.includes(flag))) {
  throw Error('--android-fixture-only requires the interactive Element fixture with Sliding Sync discovery');
}
const encryptedCommander = process.argv.includes('--encrypted-commander');
const verifyCommander = process.argv.includes('--verify-commander');
if (verifyCommander && !encryptedCommander) throw Error('--verify-commander requires --encrypted-commander');
const commander = encryptedCommander || process.argv.includes('--commander');
let encrypted = false;
let disableFixture = false;
let advertiseSliding = false;
let advertiseFamilySliding = false;
const pushFixture = process.argv.includes('--push-fixture');
const gateway = 'https://matrix.org/_matrix/push/v1/notify';
const managed = process.argv.includes('--managed-users');
const experimentalRooms = process.argv.includes('--experimental-rooms');
if (experimentalRooms && !managed) throw Error('--experimental-rooms requires --managed-users');
if (interactive && commander) throw Error('Choose --interactive or --commander, not both');
async function start() {
  server = spawn(process.execPath, ['bootstrap/index.js'], { env: { ...localAws, AWS_LAMBDA_HTTP_ENDPOINT: '127.0.0.1:31988', MATRIX_DM_TABLE: table, MATRIX_DM_SERVER: serverName, MATRIX_DM_ENCRYPTED: String(encrypted), MATRIX_DISABLE_DM_FIXTURE:String(disableFixture), MATRIX_TEST_ADVERTISE_SLIDING_SYNC:String(advertiseSliding), MATRIX_ADVERTISE_SIMPLIFIED_SLIDING_SYNC:String(advertiseFamilySliding), MATRIX_MANAGED_USERS: String(managed), MATRIX_EXPERIMENTAL_ROOMS: String(experimentalRooms), ...((commander || advertiseSliding) && { MATRIX_DM_TRACE_LOCAL: '1' }), MATRIX_PUSH_GATEWAY_URL:pushFixture || advertiseSliding ? gateway : '',
      MATRIX_PUSH_OUTBOX_ENABLED:String(pushFixture && !advertiseSliding), ...(testMedia && { AWS_ENDPOINT_URL_S3:s3Endpoint,MATRIX_DM_MEDIA_BUCKET:mediaBucket,MATRIX_LOCAL_S3_PATH_STYLE:'true' }) }, stdio: 'inherit' });
  for (let i = 0; i < 60; i++) {
    if (server.exitCode !== null) throw Error('DM server exited');
    try { if ((await fetch(base + '/health/live', { signal: AbortSignal.timeout(1000) })).ok) return; } catch {}
    await sleep(100);
  }
  throw Error('DM server never started');
}
async function stop() {
  if (server && server.exitCode === null && server.signalCode === null) {
    const exit = once(server, 'exit');
    server.kill('SIGTERM');
    await exit;
  }
}
async function request(path, { method = 'GET', body, token, status = 200, prefix = api } = {}) {
  const res = await fetch(base + prefix + path, {
    method, headers: { ...(token && { authorization: `Bearer ${token}` }), ...(body && { 'content-type': 'application/json' }) },
    body: body && JSON.stringify(body), signal: AbortSignal.timeout(10000)
  });
  assert.equal(res.status, status, `${method} ${path.split('?')[0]}`);
  return res.json();
}
try {
  if (testMedia) {
    execFileSync('docker',['run','--rm','-d','--name',mediaContainer,'-p','127.0.0.1:38082:5000',
      'motoserver/moto@sha256:1e3802c95726373544967b428201c548f0247c15b00db2d96a5ba0a77d8643b8'],{stdio:'inherit'});
    for (let attempt=0; ;attempt++) {
      try {
        execFileSync('aws',['--endpoint-url',s3Endpoint,'s3api','create-bucket','--bucket',mediaBucket],{env:localAws,stdio:'ignore'});
        break;
      } catch (error) {if(attempt===12)throw error;await sleep(300);}
    }
  }
  execFileSync('docker', ['run', '--rm', '-d', '--name', container, '-p', '127.0.0.1:38080:8000', 'amazon/dynamodb-local@sha256:7ef4a2c45b58c2901e70a4f28e0953a422c2c631baaaf5e2c15e0805740c7752', '-jar', 'DynamoDBLocal.jar', '-inMemory', '-sharedDb'], { stdio: 'inherit' });
  for (let i = 0; ; i++) {
    try { aws('list-tables'); break; } catch (e) { if (i === 20) throw e; await sleep(300); }
  }
  const createTable = () => aws('create-table', '--table-name', table, '--attribute-definitions', 'AttributeName=pk,AttributeType=S', 'AttributeName=sk,AttributeType=S', '--key-schema', 'AttributeName=pk,KeyType=HASH', 'AttributeName=sk,KeyType=RANGE', '--billing-mode', 'PAY_PER_REQUEST');
  const put = (pk,user,attributes) => aws('put-item','--table-name',table,'--item',JSON.stringify({pk:{S:pk},sk:{S:user},...Object.fromEntries(Object.entries(attributes).map(([k,v])=>[k,{S:v}]))}));
  const seed = (user, hash) => {
    if (!managed) return put('account',user,{password_hash:hash});
    put('roster',user,{activation:'original',display_name:user});
    put('credential',user,{activation:'original',epoch:'first',password_hash:hash});
  };
  createTable();
  const passwords = {};
  const hashes = {};
  for (const user of ['alice', 'bob']) {
    const password = passwords[user] = randomBytes(24).toString('base64url');
    hashes[user] = execFileSync('target/debug/examples/dm_password_hash', { input: password, encoding: 'utf8' }).trim();
    seed(user,hashes[user]);
  }
  if (!androidOnly) {
  await start();
  const discovery = await fetch(`${base}/.well-known/matrix/client`,{headers:{origin:'https://client.example'}});
  assert.equal(discovery.status,200);
  assert.equal(discovery.headers.get('access-control-allow-origin'),'*');
  assert.deepEqual(await discovery.json(),{'m.homeserver':{base_url:'https://localhost'}});
  const preflight = await fetch(`${base}/_matrix/client/v3/sync`,{method:'OPTIONS',headers:{origin:'https://client.example',
    'access-control-request-method':'GET','access-control-request-headers':'authorization, content-type'}});
  assert.equal(preflight.status,200);
  assert.match(preflight.headers.get('access-control-allow-headers'),/authorization/i);
  assert.equal(preflight.headers.get('access-control-allow-credentials'),null);
  const denied = await fetch(`${base}/_matrix/client/v3/sync`,{headers:{origin:'https://client.example'}});
  assert.equal(denied.status,401);
  assert.equal(denied.headers.get('access-control-allow-origin'),'*');
  console.log('PASS: Matrix client discovery, cross-origin preflight and authenticated route protection');
  const login = (user, password, status = 200) => request('/login', { method: 'POST', body: { type: 'm.login.password', identifier: { type: 'm.id.user', user }, password }, status });
  await login('alice', 'wrong', 403);
  await request('/sync', { status: 401 });
  const { access_token: alice, device_id: aliceDevice } = await login('alice', passwords.alice);
  const { access_token: bob, device_id: bobDevice } = await login('bob', passwords.bob);
  const versionsResponse=await fetch(`${base}/_matrix/client/versions`,{signal:AbortSignal.timeout(10000)});
  assert.equal(versionsResponse.status,200);
  const versionInfo=await versionsResponse.json();
  assert.deepEqual(versionInfo.versions,['v1.1']);
  assert.equal(versionInfo.unstable_features?.['org.matrix.msc3916.stable'],testMedia?true:undefined);
  if (testMedia) {
    const localMedia = (path,{token,...opts}={}) => fetch(base+path,{...opts,signal:AbortSignal.timeout(30000),
      headers:{...opts.headers,...(token&&{authorization:`Bearer ${token}`})}});
    const config = await localMedia('/_matrix/client/v1/media/config',{token:alice});
    assert.equal(config.status,200);
    const limit = (await config.json())['m.upload.size'];
    const message = randomBytes(6*1024*1024);
    const key = randomBytes(32), iv = randomBytes(16);
    const cipher = createCipheriv('aes-256-ctr',key,iv);
    const ciphertext = Buffer.concat([cipher.update(message),cipher.final()]);
    const uploadUrl = '/_matrix/media/v3/upload?filename=test.bin';
    const upload = await localMedia(uploadUrl,{method:'POST',token:alice,body:ciphertext});
    assert.equal(upload.status,200);
    const {content_uri:mxc} = await upload.json();
    assert.match(mxc,/^mxc:\/\/localhost\/[a-zA-Z0-9_-]{43}$/);
    const id = mxc.split('/').at(-1);
    // Ruma-based Element X chooses this versioned route via the feature flag
    // even when the server intentionally advertises only Matrix v1.1.
    const mediaPrefix=versionInfo.unstable_features?.['org.matrix.msc3916.stable']?'/_matrix/client/v1/media':'/_matrix/media/v3';
    const download = `${mediaPrefix}/download/localhost/${id}`;
    assert.equal((await localMedia(download)).status,401);
    const legacy = `/_matrix/media/v3/download/localhost/${id}`;
    assert.equal((await localMedia(legacy)).status,404);
    assert.equal((await localMedia(legacy,{token:'not-a-token'})).status,401);
    for (const [route,anonymousStatus] of [[download,401],[legacy,404]]) {
      assert.equal((await localMedia(`${route}/untrusted.html`)).status,anonymousStatus);
      assert.equal((await localMedia(`${route}/untrusted.html`,{token:'not-a-token'})).status,401);
      const unknown=route.replace(id,randomBytes(32).toString('base64url'));
      assert.equal((await localMedia(unknown,{token:bob})).status,404);
    }
    const legacyAuthenticated = await localMedia(legacy,{token:bob});
    assert.equal(legacyAuthenticated.status,200);
    assert.deepEqual(Buffer.from(await legacyAuthenticated.arrayBuffer()),ciphertext);
    assert.equal((await localMedia(download.replace('localhost/','other.example/'),{token:bob})).status,404);
    const result = await localMedia(download+'/untrusted.html',{token:bob});
    assert.equal(result.status,200);
    assert.equal(result.headers.get('content-type'),'application/octet-stream');
    assert.equal(result.headers.get('content-disposition'),'attachment');
    assert.equal(result.headers.get('cache-control'),'private, no-store');
    const downloaded = Buffer.from(await result.arrayBuffer());
    assert.deepEqual(downloaded,ciphertext);
    const decrypt = createDecipheriv('aes-256-ctr',key,iv);
    assert.deepEqual(Buffer.concat([decrypt.update(downloaded),decrypt.final()]),message);
    if (managed) {
      const lost=await login('bob',passwords.bob);
      const beforeRevocation=await localMedia(download,{token:lost.access_token});
      assert.equal(beforeRevocation.status,200);
      assert.deepEqual(Buffer.from(await beforeRevocation.arrayBuffer()),ciphertext);
      const devicePath=`/devices/${encodeURIComponent(lost.device_id)}`;
      const prompt=await request(devicePath,{method:'DELETE',token:bob,body:{},status:401});
      await request(devicePath,{method:'DELETE',token:bob,body:{auth:{type:'m.login.password',session:prompt.session,
        identifier:{type:'m.id.user',user:'bob'},password:passwords.bob}}});
      for (const route of [download,legacy]) {
        for (const suffix of ['', '/untrusted.html']) {
          const denied=await localMedia(route+suffix,{token:lost.access_token});
          assert.equal(denied.status,401);
          assert.equal((await denied.json()).errcode,'M_UNKNOWN_TOKEN');
        }
      }
      const kept=await localMedia(download,{token:bob});
      assert.equal(kept.status,200);
      assert.deepEqual(Buffer.from(await kept.arrayBuffer()),ciphertext);
      console.log('PASS: revoked device cannot fetch a known MXC attachment through any download alias');
    }
    async function* tooLarge() {
      const chunk = Buffer.alloc(1024*1024);
      for (let size=0;size<=limit;size+=chunk.length) yield chunk;
    }
    assert.equal((await localMedia(uploadUrl,{method:'POST',token:alice,body:tooLarge(),duplex:'half'})).status,413);
    console.log('PASS: authenticated media discovery, MXC upload/download, byte-exact client decryption and streaming size enforcement');
  }
  if (pushFixture) {
    const pusher = {kind:'http',app_id:'io.element.android.x',pushkey:'fake-regression-token',app_display_name:'Element X',device_display_name:'Test',lang:'en',
      profile_tag:null,data:{url:gateway,format:'event_id_only'}};
    const pushers = token => request('/pushers',{token});
    const setPusher = (token,body,status=200) => request('/pushers/set',{method:'POST',token,body,status});
    await request('/pushers',{status:401});
    await setPusher(alice,{...pusher,data:{url:'https://matrix.org.evil.test/_matrix/push/v1/notify'}},400);
    await setPusher(alice,pusher);
    const listed = await pushers(alice);
    assert.deepEqual(listed.pushers,[Object.fromEntries(Object.entries(pusher).filter(([key])=>key!=='profile_tag'))]);
    assert.deepEqual(await pushers(bob),{pushers:[]});
    await setPusher(bob,{...pusher,append:true});
    assert.deepEqual(await pushers(alice),listed);
    await setPusher(bob,pusher);
    assert.deepEqual(await pushers(alice),{pushers:[]});
    assert.deepEqual(await pushers(bob),listed);
    await setPusher(bob,{kind:null,app_id:pusher.app_id,pushkey:pusher.pushkey});
    assert.deepEqual(await pushers(bob),{pushers:[]});
    console.log('PASS: push registration is private and enforces gateway allowlisting and app/token ownership');
  }
  const device = await request(`/devices/${bobDevice}`,{token:bob});
  assert.equal(device.device_id,bobDevice);
  assert.equal(typeof device.last_seen_ts,'number');
  assert.deepEqual((await request('/devices',{token:bob})).devices,[device]);
  await request(`/devices/${bobDevice}`,{token:alice,status:404});
  const renameDevice = (token,body,status=200) => request(`/devices/${bobDevice}`,{method:'PUT',token,body,status});
  await renameDevice(alice,{display_name:'Not my device'},404);
  await renameDevice(bob,{display_name:'x'.repeat(256)},400);
  await renameDevice(bob,{display_name:'Bob’s family browser'});
  await renameDevice(bob,{});
  assert.deepEqual((await request('/devices',{token:bob})).devices,[{...device,display_name:'Bob’s family browser'}]);
  console.log('PASS: users can rename their own devices without creating or modifying another account’s devices');
  const publicKeys = (user = '@alice:localhost', device = aliceDevice) => {
    const ed = generateKeyPairSync('ed25519');
    const curve = generateKeyPairSync('x25519');
    const signatureId = `ed25519:${device}`;
    const raw = key => key.export({type:'spki', format:'der'}).subarray(-32).toString('base64').replace(/=+$/, '');
    const data = {
      algorithms: ['m.olm.v1.curve25519-aes-sha2', 'm.megolm.v1.aes-sha2'],
      device_id: device,
      keys: { [`curve25519:${device}`]: raw(curve.publicKey), [signatureId]: raw(ed.publicKey) },
      user_id: user,
    };
    const signature = sign(null, Buffer.from(JSON.stringify(data)), ed.privateKey).toString('base64').replace(/=+$/, '');
    const key = raw(generateKeyPairSync('x25519').publicKey);
    const keySignature = sign(null, Buffer.from(JSON.stringify({key})), ed.privateKey).toString('base64').replace(/=+$/, '');
    const fallbackKey = () => {
      const payload = {fallback:true,key:raw(generateKeyPairSync('x25519').publicKey)};
      const signature = sign(null,Buffer.from(JSON.stringify(payload)),ed.privateKey).toString('base64').replace(/=+$/,'');
      return {...payload,signatures:{[user]:{[signatureId]:signature}}};
    };
    return {fallbackKey,deviceKeys:{...data, signatures: {[user]: {[signatureId]: signature}}},
      oneTimeKeys:{'signed_curve25519:test':{key, signatures:{[user]:{[signatureId]:keySignature}}}}};
  };
  const {deviceKeys:signed, oneTimeKeys, fallbackKey} = publicKeys();
  const upload = (keys, status = 200, token = alice) => request('/keys/upload', {method:'POST', body:{device_keys:keys}, token, status});
  await upload({...signed, algorithms:['tampered']}, 400);
  await upload(signed, 400, bob);
  await Promise.all([upload(signed), upload(signed)]);
  await upload(publicKeys().deviceKeys, 409);
  const uploadOneTime = () => request('/keys/upload', {method:'POST', body:{one_time_keys:oneTimeKeys}, token:alice});
  assert.equal((await uploadOneTime()).one_time_key_counts.signed_curve25519, 1);
  const claim = () => request('/keys/claim', {method:'POST', token:bob, body:{one_time_keys:{'@alice:localhost':{[aliceDevice]:'signed_curve25519'}}}});
  const claims = await Promise.all([claim(),claim()]);
  const claimed = claims.flatMap(result => Object.values(result.one_time_keys['@alice:localhost']?.[aliceDevice] ?? {}));
  assert.deepEqual(claimed,Object.values(oneTimeKeys));
  console.log('PASS: signed one-time key claimed exactly once under concurrency');
  const readKeys = () => request('/keys/query', {method:'POST', body:{device_keys:{'@alice:localhost':[]}}, token:bob});
  assert.deepEqual((await readKeys()).device_keys['@alice:localhost'][aliceDevice], signed);
  const bobKeys = publicKeys('@bob:localhost',bobDevice);
  await upload(bobKeys.deviceKeys,200,bob);
  const deviceLabelCursor = (await request('/sync',{token:alice})).next_batch;
  await renameDevice(bob,{display_name:'Bob’s second label'});
  const invalidation = await request(`/sync?since=${encodeURIComponent(deviceLabelCursor)}`,{token:alice});
  assert.ok(invalidation.device_lists.changed.includes('@bob:localhost'));
  const labeled = (await request('/keys/query',{method:'POST',token:alice,body:{device_keys:{'@bob:localhost':[bobDevice]}}})).device_keys['@bob:localhost'][bobDevice];
  assert.deepEqual(labeled.unsigned,{device_display_name:'Bob’s second label'});
  delete labeled.unsigned;
  assert.deepEqual(labeled,bobKeys.deviceKeys);
  await renameDevice(bob,{display_name:'Bob’s family browser'});
  console.log('PASS: device renames invalidate peer caches and expose the label outside signed device keys');
  const bobFallback = bobKeys.fallbackKey();
  const countWithFallback = await request('/keys/upload',{method:'POST',token:bob,body:{one_time_keys:bobKeys.oneTimeKeys,fallback_keys:{'signed_curve25519:test':bobFallback}}});
  assert.equal(countWithFallback.one_time_key_counts.signed_curve25519,1);
  const claimBob = () => request('/keys/claim',{method:'POST',token:alice,body:{one_time_keys:{'@bob:localhost':{[bobDevice]:'signed_curve25519'}}}});
  assert.deepEqual((await claimBob()).one_time_keys['@bob:localhost'][bobDevice],bobKeys.oneTimeKeys);
  assert.deepEqual((await request('/sync',{token:bob})).device_unused_fallback_key_types,['signed_curve25519']);
  assert.deepEqual((await claimBob()).one_time_keys['@bob:localhost'][bobDevice],{'signed_curve25519:test':bobFallback});
  const crossIdentity = (user = '@alice:localhost') => {
    const make = usage => {
      const pair = generateKeyPairSync('ed25519');
      const raw = pair.publicKey.export({type:'spki',format:'der'}).subarray(-32).toString('base64').replace(/=+$/,'');
      return {pair,id:`ed25519:${raw}`,value:{keys:{[`ed25519:${raw}`]:raw},usage:[usage],user_id:user}};
    };
    const master = make('master');
    const subkey = usage => {
      const {value,pair,id} = make(usage);
      const sig = sign(null,Buffer.from(JSON.stringify(value)),master.pair.privateKey).toString('base64').replace(/=+$/,'');
      return {id,pair,object:{...value,signatures:{[user]:{[master.id]:sig}}}};
    };
    const self = subkey('self_signing');
    const userSigning = subkey('user_signing');
    return {keys:{master_key:master.value,self_signing_key:self.object,user_signing_key:userSigning.object},self,userSigning};
  };
  const crossPath = '/keys/device_signing/upload';
  const {keys:identity,self,userSigning} = crossIdentity();
  const {keys:rotate} = crossIdentity();
  const publish = (body,status=200,token=alice) => request(crossPath,{method:'POST',body,token,status});
  await publish(identity,400,bob);
  await publish({...identity,self_signing_key:rotate.self_signing_key},400);
  await publish(identity);
  await publish(identity);
  const queryIdentity = token => request('/keys/query',{method:'POST',token,body:{device_keys:{'@alice:localhost':[]}}});
  assert.deepEqual((await queryIdentity(alice)).user_signing_keys['@alice:localhost'],identity.user_signing_key);
  assert.deepEqual((await queryIdentity(bob)).user_signing_keys,{});
  assert.deepEqual((await queryIdentity(bob)).self_signing_keys['@alice:localhost'],identity.self_signing_key);
  const {signatures:_,...devicePayload} = signed;
  const deviceSig = sign(null,Buffer.from(JSON.stringify(devicePayload)),self.pair.privateKey).toString('base64').replace(/=+$/,'');
  const signedDevice = {...devicePayload,signatures:{'@alice:localhost':{[self.id]:deviceSig}}};
  const uploadSignatures = device => request('/keys/signatures/upload',{method:'POST',token:alice,body:{'@alice:localhost':{[aliceDevice]:device}}});
  assert.equal((await uploadSignatures({...signedDevice,algorithms:['tampered']})).failures['@alice:localhost'][aliceDevice].errcode,'M_INVALID_SIGNATURE');
  assert.deepEqual((await uploadSignatures(signedDevice)).failures,{});
  assert.deepEqual((await uploadSignatures(signedDevice)).failures,{});
  assert.equal((await queryIdentity(bob)).device_keys['@alice:localhost'][aliceDevice].signatures['@alice:localhost'][self.id],deviceSig);
  const {keys:bobIdentity} = crossIdentity('@bob:localhost');
  await publish(bobIdentity,200,bob);
  const bobMaster = bobIdentity.master_key;
  const bobMasterId = Object.values(bobMaster.keys)[0];
  const peerSig = sign(null,Buffer.from(JSON.stringify(bobMaster)),userSigning.pair.privateKey).toString('base64').replace(/=+$/,'');
  const signedMaster = {...bobMaster,signatures:{'@alice:localhost':{[userSigning.id]:peerSig}}};
  const signedPeer = await request('/keys/signatures/upload',{method:'POST',token:alice,body:{'@bob:localhost':{[bobMasterId]:signedMaster}}});
  assert.deepEqual(signedPeer.failures,{});
  const queryBob = token => request('/keys/query',{method:'POST',token,body:{device_keys:{'@bob:localhost':[]}}});
  assert.equal((await queryBob(alice)).master_keys['@bob:localhost'].signatures['@alice:localhost'][userSigning.id],peerSig);
  assert.equal((await queryBob(bob)).master_keys['@bob:localhost'].signatures,undefined);
  const uia = await publish(rotate,401);
  const auth = {type:'m.login.password',session:uia.session,identifier:{type:'m.id.user',user:'@alice:localhost'},password:passwords.alice};
  await publish({...crossIdentity().keys,auth},401);
  await publish({...rotate,auth:{...auth,password:'wrong'}},401);
  await publish({...rotate,auth});
  assert.deepEqual((await queryIdentity(bob)).master_keys['@alice:localhost'],rotate.master_key);
  assert.equal((await queryIdentity(bob)).device_keys['@alice:localhost'][aliceDevice].signatures['@alice:localhost'][self.id],undefined);
  console.log('PASS: signed cross-signing keys, device signatures, tamper rejection and UIA-protected rotation');
  const room = '!dm-fixture:localhost';
  const roomPath = `/rooms/${encodeURIComponent(room)}`;
  const backupPath = '/room_keys/version';
  const backupConfig = {algorithm:'m.megolm_backup.v1.curve25519-aes-sha2',auth_data:{public_key:'fixture-public-key'}};
  await request(backupPath,{token:bob,status:404});
  const {version:backupVersion} = await request(backupPath,{method:'POST',token:alice,body:backupConfig});
  const roomKeys = `/room_keys/keys/${encodeURIComponent(room)}`;
  const keyPath = `${roomKeys}/session-a?version=${backupVersion}`;
  const key = {first_message_index:10,forwarded_count:5,is_verified:false,session_data:{ciphertext:'opaque encrypted key'}};
  const first = await request(keyPath,{method:'PUT',token:alice,body:key});
  assert.equal(first.count,1);
  assert.deepEqual(await request(keyPath,{method:'PUT',token:alice,body:{...key,first_message_index:11}}),first);
  const preferred = {...key,is_verified:true,first_message_index:12};
  const second = await request(keyPath,{method:'PUT',token:alice,body:preferred});
  assert.notEqual(second.etag,first.etag);
  await request(keyPath,{token:bob,status:404});
  const noEncryption = await request(`${roomPath}/state/m.room.encryption/`, { token: bob, status: 404 });
  assert.equal(noEncryption.errcode, 'M_NOT_FOUND');
  assert.equal((await request(`${roomPath}/state/m.room.member/${encodeURIComponent('@alice:localhost')}`, { token: bob })).membership, 'join');
  await request(`/rooms/${encodeURIComponent('!other:localhost')}/state`, { token: bob, status: 403 });
  const initial = await request('/sync', { token: bob });
  const capabilities = (await request('/capabilities',{token:bob})).capabilities;
  assert.equal(capabilities['m.change_password'].enabled,managed);
  assert.equal(capabilities['m.set_displayname'].enabled,false);
  assert.deepEqual(capabilities['m.room_versions'],{default:'6',available:{'6':'stable'}});
  const savedLazy = (await request('/user/%40bob%3Alocalhost/filter',{method:'POST',token:bob,body:{room:{state:{lazy_load_members:true}}}})).filter_id;
  const lazy = await request(`/sync?filter=${savedLazy}`,{token:bob});
  assert.deepEqual(lazy.rooms.join[room].state.events.filter(e=>e.type==='m.room.member').map(e=>e.state_key),['@bob:localhost']);
  assert.equal((await request(`${roomPath}/members?membership=join`,{token:bob})).chunk.length,2);
  console.log('PASS: Element lazy-member filter keeps own state, with full membership available separately');
  const rules = await request('/pushrules/',{token:bob});
  assert.ok(rules.global.override.some(rule=>rule.rule_id==='.m.rule.master'));
  assert.deepEqual(initial.account_data.events.find(event=>event.type==='m.push_rules').content,rules);
  assert.equal(initial.rooms.join[room].state.events.filter(e => e.type === 'm.room.member').length, 2);
  await request(`/sync?since=${initial.next_batch}`, { token: alice, status: 400 });
  const send = (token, txn, body, path = roomPath, status = 200) => request(`${path}/send/m.room.message/${txn}`, { method: 'PUT', token, body: { msgtype: 'm.text', body }, status });
  await send(alice, 'outside', 'rejected', `/rooms/${encodeURIComponent('!other:localhost')}`, 403);
  const results = await Promise.all([send(alice, 'a', 'hello Bob'), send(alice, 'a', 'hello Bob')]);
  assert.equal(results[0].event_id, results[1].event_id);
  const opaque = {algorithm:'m.olm.v1.curve25519-aes-sha2',ciphertext:{fixture:{type:0,body:'opaque test ciphertext'}}};
  await request('/sendToDevice/m.room.encrypted/large-batch-envelope',{method:'PUT',token:alice,body:{messages:{},padding:'x'.repeat(20*1024)}});
  console.log('PASS: to-device batch envelope can exceed the ordinary JSON body limit');
  const deliver = () => request('/sendToDevice/m.room.encrypted/retry', {method:'PUT', token:alice, body:{messages:{'@bob:localhost':{[bobDevice]:opaque}}}});
  await Promise.all([deliver(),deliver()]);
  const oldSync = token => request(`/sync?since=${encodeURIComponent(initial.next_batch)}`, {token});
  const dropped = await oldSync(bob);
  assert.deepEqual(dropped.to_device.events,[{type:'m.room.encrypted',sender:'@alice:localhost',content:opaque}]);
  const cryptoSlide = (token,since,pos,status=200,limit=1) => request(`/org.matrix.simplified_msc3575/sync${pos?`?pos=${encodeURIComponent(pos)}`:''}`,{
    prefix:'/_matrix/client/unstable',method:'POST',token,status,body:{conn_id:'local-crypto',extensions:{to_device:{enabled:true,since,limit},e2ee:{enabled:true}}}});
  let droppedSlide;
  if (experimentalRooms) {
    droppedSlide = await cryptoSlide(bob);
    assert.deepEqual(droppedSlide.extensions.to_device.events,dropped.to_device.events);
    assert.ok(droppedSlide.extensions.e2ee.device_lists.changed.includes('@alice:localhost'));
    assert.equal(typeof droppedSlide.extensions.e2ee.device_one_time_keys_count.signed_curve25519,'number');
    assert.ok(Array.isArray(droppedSlide.extensions.e2ee.device_unused_fallback_key_types));
    assert.deepEqual((await cryptoSlide(bob,undefined,undefined,200,0)).extensions.to_device.events,[]);
    await cryptoSlide(alice,droppedSlide.extensions.to_device.next_batch,undefined,400);
    assert.deepEqual((await cryptoSlide(alice)).extensions.to_device.events,[]);
  }
  await stop(); await start();
  assert.equal((await request(`/devices/${bobDevice}`,{token:bob})).display_name,'Bob’s family browser');
  const replacement = (await login('alice',passwords.alice)).access_token;
  assert.deepEqual(await request(keyPath,{token:replacement}),preferred);
  assert.deepEqual((await request(`${roomKeys}?version=${backupVersion}`,{token:alice})).sessions,{'session-a':preferred});
  const nextBackup = await request(backupPath,{method:'POST',token:alice,body:backupConfig});
  assert.equal((await request(keyPath,{method:'PUT',token:alice,body:key,status:403})).current_version,nextBackup.version);
  const removed = await request(keyPath,{method:'DELETE',token:replacement});
  assert.equal(removed.count,0);
  await request(`${backupPath}/${nextBackup.version}`,{method:'DELETE',token:alice});
  await request(backupPath,{token:alice,status:404});
  console.log('PASS: versioned encrypted backup, replacement preference, account isolation and retrieval by a new device after restart');
  const replayed = await oldSync(bob);
  assert.deepEqual(replayed.to_device.events,dropped.to_device.events);
  assert.deepEqual((await request(`/sync?since=${encodeURIComponent(replayed.next_batch)}`, {token:bob})).to_device.events,[]);
  assert.deepEqual((await request('/sync', {token:alice})).to_device.events,[]);
  console.log('PASS: to-device delivery survives a lost sync response and restart, with no duplicate or cross-device leak');
  if (experimentalRooms) {
    const replay = await cryptoSlide(bob);
    assert.deepEqual(replay.extensions.to_device.events,droppedSlide.extensions.to_device.events);
    const caughtUp = await cryptoSlide(bob,replayed.next_batch.split('~')[1],replay.pos);
    assert.deepEqual(caughtUp.extensions.to_device.events,[]);
    assert.equal(caughtUp.extensions.e2ee.device_lists,undefined);
    console.log('PASS: Sliding Sync encryption extensions replay after restart, share classic inbox positions and isolate sessions');
  }
  const {access_token:bobSecond,device_id:bobSecondDevice} = await login('bob',passwords.bob);
  const secondKeys=publicKeys('@bob:localhost',bobSecondDevice);
  await upload(secondKeys.deviceKeys,200,bobSecond);
  if (managed) await request('/keys/upload',{method:'POST',token:bobSecond,body:{one_time_keys:secondKeys.oneTimeKeys}});
  const bobBaseline = (await request('/sync',{token:bob})).next_batch;
  const bobSecondBaseline = (await request('/sync',{token:bobSecond})).next_batch;
  const sendVerification = (kind,txn,messages,status=200) => request(`/sendToDevice/${kind}/${txn}`,{method:'PUT',token:alice,body:{messages},status});
  const verification = {transaction_id:'sas-fixture',from_device:aliceDevice,methods:['m.sas.v1'],timestamp:Date.now()};
  const direct = {'@bob:localhost':{'*':verification,[bobDevice]:{...verification,methods:['m.sas.v1','m.qr_code.show.v1']}}};
  await Promise.all([sendVerification('m.key.verification.request','verify',direct),sendVerification('m.key.verification.request','verify',direct)]);
  const firstInbox = await request(`/sync?since=${encodeURIComponent(bobBaseline)}`,{token:bob});
  const secondInbox = await request(`/sync?since=${encodeURIComponent(bobSecondBaseline)}`,{token:bobSecond});
  assert.deepEqual(firstInbox.to_device.events,[{type:'m.key.verification.request',sender:'@alice:localhost',content:direct['@bob:localhost'][bobDevice]}]);
  assert.deepEqual(secondInbox.to_device.events,[{type:'m.key.verification.request',sender:'@alice:localhost',content:verification}]);
  await sendVerification('m.key.verification.cancel','verify',{'@bob:localhost':{[bobDevice]:{transaction_id:'sas-fixture',code:'m.user',reason:'Test canceled'}}});
  assert.equal((await request(`/sync?since=${encodeURIComponent(firstInbox.next_batch)}`,{token:bob})).to_device.events[0].type,'m.key.verification.cancel');
  await sendVerification('m.key.verification.request','outside',{'@outside:localhost':{'*':verification}},403);
  console.log('PASS: verification event transport, deduplicated wildcard delivery and recipient isolation');
  if (managed) {
    const lostPath=`/devices/${bobSecondDevice}`;
    const prompt=await request(lostPath,{method:'DELETE',token:bob,body:{},status:401});
    await request(lostPath,{method:'DELETE',token:bob,body:{auth:{type:'m.login.password',session:prompt.session,
      identifier:{type:'m.id.user',user:'bob'},password:passwords.bob}}});
    const lostHead=()=>JSON.parse(aws('get-item','--table-name',table,'--consistent-read','--key',JSON.stringify({pk:{S:`inbox#bob#${bobSecondDevice}`},sk:{S:'head'}}))).Item.seq.N;
    const before=lostHead();
    const cursor=(await request('/sync',{token:bob})).next_batch;
    await sendVerification('m.key.verification.request','after-revoke',{'@bob:localhost':{'*':verification,[bobSecondDevice]:verification}});
    const after=await request(`/sync?since=${encodeURIComponent(cursor)}`,{token:bob});
    assert.deepEqual(after.to_device.events,[{type:'m.key.verification.request',sender:'@alice:localhost',content:verification}]);
    assert.equal(lostHead(),before);
    const keys=await request('/keys/query',{method:'POST',token:alice,body:{device_keys:{'@bob:localhost':[]}}});
    assert.deepEqual(Object.keys(keys.device_keys['@bob:localhost']),[bobDevice]);
    const explicitKeys=await request('/keys/query',{method:'POST',token:alice,body:{device_keys:{'@bob:localhost':[bobSecondDevice,bobDevice]}}});
    assert.deepEqual(Object.keys(explicitKeys.device_keys['@bob:localhost']),[bobDevice]);
    console.log('PASS: wildcard shares reach the active device without advancing the revoked inbox');
    const poolRevision=()=>JSON.parse(aws('get-item','--table-name',table,'--consistent-read','--key',JSON.stringify({pk:{S:'one-time#bob'},sk:{S:bobSecondDevice}}),'--projection-expression','revision')).Item.revision.N;
    const rev=poolRevision();
    const claim=await request('/keys/claim',{method:'POST',token:alice,body:{one_time_keys:{'@bob:localhost':{
      [bobDevice]:'signed_curve25519',[bobSecondDevice]:'signed_curve25519',
    }}}});
    assert.deepEqual(Object.keys(claim.one_time_keys['@bob:localhost']),[bobDevice]);
    assert.equal(poolRevision(),rev);
    console.log('PASS: batch claim returns active device keys without consuming a revoked device key');
  }
  assert.equal((await uploadOneTime()).one_time_key_counts.signed_curve25519, 0);
  assert.deepEqual((await claim()).one_time_keys, {});
  const fallbackA = fallbackKey();
  const fallbackB = fallbackKey();
  const uploadFallback = (id,key) => request('/keys/upload',{method:'POST',token:alice,body:{fallback_keys:{[id]:key}}});
  // A real client can reuse an identifier across the OTK and fallback maps.
  await uploadFallback('signed_curve25519:test',fallbackA);
  assert.deepEqual((await request('/sync',{token:alice})).device_unused_fallback_key_types,['signed_curve25519']);
  for (const result of await Promise.all([claim(),claim()])) {
    assert.deepEqual(result.one_time_keys['@alice:localhost'][aliceDevice],{'signed_curve25519:test':fallbackA});
  }
  await uploadFallback('signed_curve25519:test',fallbackA);
  assert.deepEqual((await request('/sync',{token:alice})).device_unused_fallback_key_types,[]);
  await uploadFallback('signed_curve25519:fallback-b',fallbackB);
  await uploadFallback('signed_curve25519:test',fallbackA);
  assert.deepEqual((await request('/sync',{token:alice})).device_unused_fallback_key_types,['signed_curve25519']);
  assert.deepEqual((await claim()).one_time_keys['@alice:localhost'][aliceDevice],{'signed_curve25519:fallback-b':fallbackB});
  console.log('PASS: reusable fallback key, used/unused sync state and safe replacement on retries');
  assert.deepEqual((await readKeys()).device_keys['@alice:localhost'][aliceDevice], signed);
  console.log('PASS: signed public device keys, owner authorization, retry and immutable identity across restart');
  const synced = await request(`/sync?since=${initial.next_batch}`, { token: bob });
  const timeline = synced.rooms.join[room].timeline.events;
  assert.deepEqual(timeline.map(e => e.content.body), ['hello Bob']);
  assert.equal(timeline[0].unsigned, undefined);
  await send(bob, 'b', 'hello Alice');
  const history = await request(`${roomPath}/messages?dir=b`, { token: alice });
  assert.deepEqual(history.chunk.map(e => e.content.body), ['hello Alice', 'hello Bob']);
  assert.equal(history.chunk[1].unsigned.transaction_id, 'a');
  const filterPath = '/user/%40alice%3Alocalhost/filter';
  const filterBody = {room:{timeline:{limit:1}}};
  const filter = (await request(filterPath,{method:'POST',token:alice,body:filterBody})).filter_id;
  assert.deepEqual(await request(`${filterPath}/${filter}`,{token:alice}),filterBody);
  await request(`${filterPath}/${filter}`,{token:bob,status:403});
  await request(`/sync?filter=${filter}`,{token:bob,status:404});
  const filtered = (await request(`/sync?filter=${filter}`,{token:alice})).rooms.join[room].timeline;
  assert.equal(filtered.limited,true);
  assert.deepEqual(filtered.events.map(event=>event.content.body),['hello Alice']);
  const older = await request(`${roomPath}/messages?dir=b&from=${encodeURIComponent(filtered.prev_batch)}`,{token:alice});
  assert.deepEqual(older.chunk.map(event=>event.content.body),['hello Bob']);
  console.log('PASS: private saved timeline filter, sync truncation and back-pagination');
  assert.ok(history.chunk.every(event => event.room_id === room));
  console.log('PASS: password login, private membership, concurrent send retry, durable sync across restart, two-way messages and history');
  if (managed) {
    const issue = mode => {
      const stdout = execFileSync('script',['-q','-e','--echo','never','-c',`node scripts/account-password.mjs ${mode} ${table} charlie`,'/dev/null'], {
        env:localAws, encoding:'utf8', stdio:['ignore','pipe','ignore'], timeout:15000,
      });
      const password = stdout.match(/^Password: ([A-Za-z0-9_-]+)\r?$/m)?.[1];
      if (!password) throw Error('Operator did not issue a password');
      return password;
    };
    put('roster','charlie',{activation:'original',display_name:'Charlie'});
    await login('charlie',passwords.bob,403);
    const initialPassword = issue('issue');
    const charlie = (await login('charlie',initialPassword)).access_token;
    assert.deepEqual((await request('/sync',{token:charlie})).rooms.join,{});
    assert.deepEqual((await request('/joined_rooms',{token:charlie})).joined_rooms,[]);
    assert.deepEqual((await request('/joined_rooms',{token:alice})).joined_rooms,[room]);
    assert.deepEqual(await request('/profile/%40charlie%3Alocalhost',{token:alice}),{displayname:'Charlie'});
    const search = (search_term,token=alice,status=200,limit) => request('/user_directory/search',{method:'POST',token,status,body:{search_term,limit}});
    assert.deepEqual(await search('ChArLiE'),{results:[{user_id:'@charlie:localhost',display_name:'Charlie'}],limited:false});
    assert.deepEqual((await search('@charlie:localhost')).results.map(row=>row.user_id),['@charlie:localhost']);
    assert.deepEqual(await search(' '),{results:[],limited:false});
    assert.deepEqual(await search('charlie',alice,200,0),{results:[],limited:true});
    await search('charlie',null,401);
    await request('/profile/%40charlie%3Aother.example',{token:alice,status:404});
    await request(`${roomPath}/messages?dir=b`,{token:charlie,status:403});
    await send(charlie,'blocked','not a member',roomPath,403);
    aws('delete-item','--table-name',table,'--key',JSON.stringify({pk:{S:'roster'},sk:{S:'charlie'}}));
    assert.deepEqual(await search('charlie'),{results:[],limited:false});
    console.log('PASS: authenticated local directory finds managed users and omits removed roster entries');
    await request('/account/whoami',{token:charlie,status:401});
    await login('charlie',initialPassword,403);
    put('roster','charlie',{activation:'reactivated',display_name:'Charlie'});
    await request('/account/whoami',{token:charlie,status:401});
    await login('charlie',initialPassword,403);
    const reissued = issue('issue');
    const enrolled = (await login('charlie',reissued)).access_token;
    const reset = issue('reset');
    await request('/account/whoami',{token:enrolled,status:401});
    await login('charlie',reissued,403);
    const {access_token:current,device_id:charlieDevice} = await login('charlie',reset);
    if (experimentalRooms) {
      const create = (body,status=200) => request('/createRoom',{method:'POST',token:alice,body,status});
      await create({visibility:'public'},400);
      await create({invite:['@outside:localhost']},403);
      const encryption = {type:'m.room.encryption',state_key:'',content:{algorithm:'m.megolm.v1.aes-sha2'}};
      await create({initial_state:[{...encryption,content:{algorithm:'none'}}]},400);
      await create({initial_state:[encryption,encryption]},400);
      await create({initial_state:[{type:'m.room.join_rules',content:{join_rule:'public'}}]},400);
      await create({creation_content:{'m.federate':true}},400);
      await create({initial_state:[{type:'m.room.history_visibility',content:{history_visibility:'world_readable'}}]},400);
      assert.equal((await create({room_version:'12'},400)).errcode,'M_UNSUPPORTED_ROOM_VERSION');
      const initialAvatar = {url:'mxc://localhost/initial-avatar'};
      const newRoom = (await create({name:'Family chat',visibility:'private',preset:'private_chat',creation_content:{'m.federate':false},
        room_version:'6',invite:['@bob:localhost'],initial_state:[encryption,{type:'m.room.avatar',content:initialAvatar},
          {type:'m.room.guest_access',content:{guest_access:'forbidden'}},{type:'m.room.history_visibility',content:{history_visibility:'shared'}}]})).room_id;
      const path = `/rooms/${encodeURIComponent(newRoom)}`;
      const join = (token,status=200) => request(`/join/${encodeURIComponent(newRoom)}`,{method:'POST',token,body:{},status});
      const invite = (token,user,status=200) => request(`${path}/invite`,{method:'POST',token,body:{user_id:user},status});
      await join(current,403);
      await request(`${path}/messages?dir=b`,{token:current,status:403});
      const encryptedSend = (token,txn,ciphertext,status=200) => request(`${path}/send/m.room.encrypted/${txn}`,{method:'PUT',token,status,
        body:{algorithm:'m.megolm.v1.aes-sha2',session_id:'test',ciphertext}});
      await encryptedSend(current,'outside','outsider',403);
      assert.ok(!(await request('/sync',{token:current})).rooms.invite[newRoom]);
      await request(`${path}/state`,{token:current,status:403});
      await invite(bob,'@charlie:localhost',403);
      await invite(alice,'@alice:localhost',403);
      const inviteSync = await request('/sync',{token:bob});
      const before = inviteSync.rooms;
      assert.ok(before.invite[newRoom].invite_state.events.some(e => e.type==='m.room.encryption'));
      assert.deepEqual(before.invite[newRoom].invite_state.events.find(e=>e.type==='m.room.avatar').content,initialAvatar);
      assert.deepEqual(Object.keys(before.invite[newRoom]),['invite_state']);
      assert.equal(before.join[newRoom],undefined);
      const sinceInvite = encodeURIComponent(inviteSync.next_batch);
      assert.equal((await request(`/sync?since=${sinceInvite}`,{token:bob})).rooms.invite[newRoom],undefined);
      assert.ok((await request(`/sync?since=${sinceInvite}&full_state=true`,{token:bob})).rooms.invite[newRoom]);
      await Promise.all([join(bob),join(bob)]);
      assert.deepEqual(await request(`${path}/state/m.room.avatar`,{token:bob}),initialAvatar);
      assert.deepEqual(await request(`${path}/state/m.room.guest_access`,{token:bob}),{guest_access:'forbidden'});
      assert.deepEqual(await request(`${path}/state/m.room.history_visibility`,{token:bob}),{history_visibility:'shared'});
      console.log('PASS: private room creation accepts safe client initial state and rejects incompatible overrides');
      await invite(alice,'@bob:localhost',403);
      await invite(bob,'@charlie:localhost',403);
      const accountPath = '/user/%40bob%3Alocalhost/account_data/m.secret_storage.default_key';
      const roomData = `/user/%40bob%3Alocalhost${path}/account_data/test.preference`;
      const dataCursor = (await request('/sync',{token:bob})).next_batch;
      await request(accountPath,{token:alice,status:403});
      await request(accountPath,{token:bob,status:404});
      await Promise.all([request(accountPath,{method:'PUT',token:bob,body:{key:'test-key-id'}}),request(roomData,{method:'PUT',token:bob,body:{enabled:true}})]);
      const data = await request(`/sync?since=${encodeURIComponent(dataCursor)}`,{token:bob});
      assert.deepEqual(data.account_data.events,[{type:'m.secret_storage.default_key',content:{key:'test-key-id'}}]);
      assert.deepEqual(data.rooms.join[newRoom].account_data.events,[{type:'test.preference',content:{enabled:true}}]);
      const noRepeat = await request(`/sync?since=${encodeURIComponent(data.next_batch)}`,{token:bob});
      assert.deepEqual(noRepeat.account_data.events,[]);
      assert.equal(noRepeat.rooms.join[newRoom],undefined);
      const typingCursor = (await request('/sync',{token:bob})).next_batch;
      const typingPath = `${path}/typing/%40alice%3Alocalhost`;
      await request(typingPath,{method:'PUT',token:bob,body:{typing:true},status:403});
      await request(`${path}/typing/%40charlie%3Alocalhost`,{method:'PUT',token:current,body:{typing:true},status:403});
      await request(typingPath,{method:'PUT',token:alice,body:{typing:true,timeout:1250}});
      const activeTyping = await request(`/sync?since=${encodeURIComponent(typingCursor)}`,{token:bob});
      assert.deepEqual(activeTyping.rooms.join[newRoom].ephemeral.events,[{type:'m.typing',content:{user_ids:['@alice:localhost']}}]);
      assert.equal((await request(`/sync?since=${encodeURIComponent(activeTyping.next_batch)}`,{token:bob})).rooms.join[newRoom],undefined);
      await sleep(1300);
      const expiredTyping = await request(`/sync?since=${encodeURIComponent(activeTyping.next_batch)}`,{token:bob});
      assert.deepEqual(expiredTyping.rooms.join[newRoom].ephemeral.events,[{type:'m.typing',content:{user_ids:[]}}]);
      const idleStart = performance.now();
      const idle = await request(`/sync?since=${encodeURIComponent(expiredTyping.next_batch)}&timeout=250`,{token:bob});
      assert.equal(idle.next_batch,expiredTyping.next_batch);
      assert.ok(performance.now()-idleStart>=200);
      const waitStart = performance.now();
      const waiter = request(`/sync?since=${encodeURIComponent(idle.next_batch)}&timeout=5000`,{token:bob});
      await sleep(300);
      await request(typingPath,{method:'PUT',token:alice,body:{typing:true,timeout:30000}});
      const restarted = await waiter;
      assert.deepEqual(restarted.rooms.join[newRoom].ephemeral.events[0].content.user_ids,['@alice:localhost']);
      assert.ok(performance.now()-waitStart<4000,'long poll should return before its deadline');
      await request(typingPath,{method:'PUT',token:alice,body:{typing:false}});
      assert.deepEqual((await request(`/sync?since=${encodeURIComponent(restarted.next_batch)}`,{token:bob})).rooms.join[newRoom].ephemeral.events[0].content.user_ids,[]);
      console.log('PASS: private typing, expiry without a write and explicit stop');
      const subscription = {timeline_limit:2,required_state:[['m.room.encryption',''],['m.room.member','$ME']]};
      const slidingBody = {conn_id:'local-test',room_subscriptions:{[newRoom]:subscription}};
      const slide = (token,pos,status=200,body=slidingBody) => request(`/org.matrix.simplified_msc3575/sync${pos?`?pos=${encodeURIComponent(pos)}`:''}`,{prefix:'/_matrix/client/unstable',method:'POST',token,status,body});
      const slidingEndpoint = '/org.matrix.simplified_msc3575/sync';
      const slidingRequest = {prefix:'/_matrix/client/unstable',method:'POST',token:bob,body:slidingBody};
      for (const query of ['timeout=bad','set_presence=unknown']) {
        assert.equal((await request(`${slidingEndpoint}?${query}`,{...slidingRequest,status:400})).errcode,'M_INVALID_PARAM');
      }
      assert.ok((await request(`${slidingEndpoint}?set_presence=offline`,slidingRequest)).pos);
      const broken = await fetch(`${base}/_matrix/client/unstable${slidingEndpoint}`,{method:'POST',headers:{authorization:`Bearer ${bob}`,'content-type':'application/json'},body:'{',signal:AbortSignal.timeout(10000)});
      assert.equal(broken.status,400);
      assert.equal((await broken.json()).errcode,'M_BAD_JSON');
      const slideBefore = await slide(bob);
      assert.equal(slideBefore.rooms[newRoom].initial,true);
      assert.deepEqual(slideBefore.rooms[newRoom].required_state.map(e=>[e.type,e.state_key]).sort(),[['m.room.encryption',''],['m.room.member','@bob:localhost']]);
      assert.deepEqual((await slide(bob,slideBefore.pos)).rooms,{});
      assert.deepEqual((await slide(current)).rooms,{});
      assert.equal((await slide(alice,slideBefore.pos,400)).errcode,'M_UNKNOWN_POS');
      assert.equal((await slide(bob,slideBefore.pos,400,{...slidingBody,conn_id:'other'})).errcode,'M_UNKNOWN_POS');
      const listConfig = {ranges:[[0,5]],timeline_limit:1,required_state:[['m.room.encryption','']]};
      const listed = {conn_id:'room-list-test',lists:{all:{...listConfig,filters:{is_encrypted:true}},invites:{...listConfig,filters:{is_invite:true}}}};
      const outsiderList = await slide(current,undefined,200,listed);
      assert.equal(outsiderList.lists.all.count,0);
      assert.deepEqual(outsiderList.rooms,{});
      const bobList = await slide(bob,undefined,200,listed);
      assert.ok(bobList.lists.all.ops[0].room_ids.includes(newRoom));
      assert.equal(bobList.rooms[newRoom].timeline.length,1);
      assert.deepEqual((await slide(bob,bobList.pos,200,listed)).lists.all.ops,[]);
      const expanded = {...listed,lists:{...listed.lists,all:{...listed.lists.all,timeline_limit:3,required_state:[['m.room.name','']]}}};
      const refreshed = await slide(bob,bobList.pos,200,expanded);
      assert.equal(refreshed.rooms[newRoom].initial,true);
      assert.equal(refreshed.rooms[newRoom].num_live,0);
      assert.equal(refreshed.rooms[newRoom].expanded_timeline,true);
      assert.ok(refreshed.rooms[newRoom].timeline.length>1);
      assert.ok(refreshed.rooms[newRoom].required_state.some(e=>e.type==='m.room.name'));
      console.log('PASS: Sliding Sync accepts a changed room projection on the same connection');
      const tagPath = `/user/%40bob%3Alocalhost${path}/tags`;
      assert.deepEqual(await request(tagPath,{token:bob}),{tags:{}});
      const setTag = (tag,content,token=bob,status=200) => request(`${tagPath}/${tag}`,{method:'PUT',token,body:content,status});
      await setTag('m.favourite',{order:2},bob,400);
      await setTag('m.favourite',{order:0.5},alice,403);
      await Promise.all([setTag('m.favourite',{order:0.5}),setTag('u.family',{})]);
      assert.deepEqual(await request(tagPath,{token:bob}),{tags:{'m.favourite':{order:0.5},'u.family':{}}});
      const tagSlide = {...listed,lists:{tagged:{...listConfig,filters:{tags:['m.favourite']}},excluded:{...listConfig,filters:{tags:['m.favourite'],not_tags:['u.family']}}}};
      const tagList = await slide(bob,undefined,200,tagSlide);
      assert.equal(tagList.lists.tagged.count,1);
      assert.equal(tagList.lists.excluded.count,0);
      await request(`${tagPath}/m.favourite`,{method:'DELETE',token:bob});
      const untagged = await slide(bob,tagList.pos,200,tagSlide);
      assert.equal(untagged.lists.tagged.count,0);
      assert.deepEqual(untagged.lists.tagged.ops,[{op:'INVALIDATE',range:[0,5]}]);
      console.log('PASS: concurrent private tags, exclusion precedence and list invalidation after tag removal');
      const dmPath = '/user/%40bob%3Alocalhost/account_data/m.direct';
      const opts = {timeline_limit:0,required_state:[]};
      const discovery = {lists:{direct:{...opts,filters:{is_dm:true,not_room_types:['m.space'],room_name_like:'fAMILY'}},
        spaces:{...opts,filters:{room_types:['m.space']}},untyped:{...opts,filters:{room_types:[null],room_name_like:'family'}}}};
      const beforeDirect = await slide(bob,undefined,200,discovery);
      assert.equal(beforeDirect.lists.direct.count,0);
      assert.equal(beforeDirect.lists.spaces.count,0);
      assert.deepEqual(beforeDirect.lists.untyped.ops[0].room_ids,[newRoom]);
      await request(dmPath,{method:'PUT',token:bob,body:{'@alice:localhost':[newRoom]}});
      const afterDirect = await slide(bob,beforeDirect.pos,200,{...discovery,conn_id:null});
      assert.equal(afterDirect.lists.direct.count,1);
      assert.equal(afterDirect.rooms[newRoom].is_dm,true);
      assert.equal((await slide(alice,undefined,200,discovery)).lists.direct.count,0);
      await request(dmPath,{method:'PUT',token:bob,body:{}});
      const clearedDm = await slide(bob,afterDirect.pos,200,discovery);
      assert.equal(clearedDm.rooms[newRoom].is_dm,false);
      assert.equal(clearedDm.lists.direct.count,0);
      console.log('PASS: Sliding Sync room type, name and private DM filters, including clearing a DM flag');
      const accountSlide = {...listed,extensions:{account_data:{enabled:true,lists:['all'],rooms:[]}}};
      await request(`/user/%40bob%3Alocalhost${roomPath}/account_data/test.scope`,{method:'PUT',token:bob,body:{scope:'fixture'}});
      const accountInitial = await slide(bob,undefined,200,accountSlide);
      assert.ok(accountInitial.extensions.account_data.global.some(e=>e.type==='m.push_rules'));
      assert.ok(accountInitial.extensions.account_data.rooms[newRoom].some(e=>e.type==='test.preference'));
      const sameAccount = await slide(bob,accountInitial.pos,200,accountSlide);
      assert.deepEqual(sameAccount.extensions.account_data,{global:[],rooms:{}});
      const expandAccount = {...accountSlide,room_subscriptions:{[room]:{timeline_limit:0,required_state:[]}},
        extensions:{account_data:{enabled:true,lists:['all'],rooms:[room]}}};
      const expandedAccount = await slide(bob,sameAccount.pos,200,expandAccount);
      assert.deepEqual(expandedAccount.extensions.account_data.rooms,{[room]:[{type:'test.scope',content:{scope:'fixture'}}]});
      const excludeRooms = {...accountSlide,extensions:{account_data:{enabled:true,lists:[],rooms:[]}}};
      assert.deepEqual((await slide(bob,undefined,200,excludeRooms)).extensions.account_data.rooms,{});
      console.log('PASS: Sliding Sync account data respects list selection and incremental positions');
      const typingSlide = {...slidingBody,extensions:{typing:{enabled:true}}};
      const idleSlide = await slide(bob,undefined,200,typingSlide);
      await request(typingPath,{method:'PUT',token:alice,body:{typing:true,timeout:30000}});
      assert.deepEqual((await slide(current,undefined,200,typingSlide)).extensions.typing.rooms,{});
      const activeSlide = await slide(bob,idleSlide.pos,200,typingSlide);
      assert.deepEqual(activeSlide.extensions.typing.rooms[newRoom],{type:'m.typing',content:{user_ids:['@alice:localhost']}});
      assert.deepEqual((await slide(bob,activeSlide.pos,200,typingSlide)).extensions.typing.rooms,{});
      await request(typingPath,{method:'PUT',token:alice,body:{typing:false}});
      assert.deepEqual((await slide(bob,activeSlide.pos,200,typingSlide)).extensions.typing.rooms[newRoom].content.user_ids,[]);
      console.log('PASS: Sliding Sync typing is scoped, deduplicated and cleared on stop');
      const roomRule = `/pushrules/global/room/${encodeURIComponent(newRoom)}`;
      const beforeMute = (await request('/sync',{token:bob})).next_batch;
      await request(roomRule,{method:'PUT',token:bob,body:{actions:['dont_notify']}});
      const matchRule = rules => rules.global.room?.find(rule=>rule.rule_id===newRoom);
      assert.deepEqual(matchRule(await request('/pushrules/',{token:bob})).actions,['dont_notify']);
      assert.equal(matchRule(await request('/pushrules/',{token:alice})),undefined);
      const pushEvents = response => response.account_data.events.filter(event=>event.type==='m.push_rules');
      for (const suffix of ['',`?since=${encodeURIComponent(beforeMute)}`]) {
        const events = pushEvents(await request(`/sync${suffix}`,{token:bob}));
        assert.equal(events.length,1);
        assert.deepEqual(matchRule(events[0].content).actions,['dont_notify']);
      }
      await request(roomRule,{method:'DELETE',token:bob});
      assert.equal(matchRule(await request('/pushrules/',{token:bob})),undefined);
      console.log('PASS: room mute rules are private, synced, and removable');
      const readPusher = {kind:'http',app_id:'test.android',pushkey:'local-read-test',app_display_name:'Test',device_display_name:'Test',lang:'en',data:{url:gateway,format:'event_id_only'}};
      if (pushFixture) await request('/pushers/set',{method:'POST',token:bob,body:readPusher});
      const bobCursor = (await request('/sync',{token:bob})).next_batch;
      await send(alice,'plaintext','no plaintext',path,400);
      const duplicate = await Promise.all([encryptedSend(alice,'same','first'),encryptedSend(alice,'same','first')]);
      assert.equal(duplicate[0].event_id,duplicate[1].event_id);
      for (let i=0;i<9;i++) await encryptedSend(alice,`new-${i}`,`encrypted-${i}`);
      const pendingStart = performance.now();
      const delta = await request(`/sync?since=${encodeURIComponent(bobCursor)}&timeout=5000`,{token:bob});
      assert.ok(performance.now()-pendingStart<4000,'pending room events should return without waiting for the deadline');
      console.log('PASS: sync waits when idle, wakes for typing and returns queued room events promptly');
      const tail = delta.rooms.join[newRoom].timeline;
      const slidingDeltaResponse = await slide(bob,slideBefore.pos);
      const slidingDelta = slidingDeltaResponse.rooms[newRoom];
      assert.equal(slidingDelta.bump_stamp,slidingDelta.timeline.at(-1).origin_server_ts);
      assert.ok(slidingDelta.bump_stamp>slideBefore.rooms[newRoom].bump_stamp);
      assert.equal(slidingDelta.initial,false);
      assert.deepEqual(slidingDelta.required_state,[],'message-only updates should not repeat required state');
      assert.equal(slidingDelta.limited,true);
      assert.equal(slidingDelta.num_live,2);
      assert.deepEqual(slidingDelta.timeline.map(e=>e.event_id),tail.events.slice(-2).map(e=>e.event_id));
      assert.ok((await request(`${path}/messages?dir=b&from=${encodeURIComponent(slidingDelta.prev_batch)}`,{token:bob})).chunk.length);
      console.log('PASS: experimental sliding sync subscriptions, signed positions and bounded incremental timelines');
      assert.equal(tail.events.length,8);
      assert.equal(tail.limited,true);
      const lazy = encodeURIComponent(JSON.stringify({types:['m.room.encrypted'],lazy_load_members:true}));
      const range = `${path}/messages?dir=f&from=${encodeURIComponent(bobCursor)}&to=${encodeURIComponent(delta.next_batch)}&limit=50&filter=${lazy}`;
      const page = await request(range,{token:bob});
      assert.equal(page.chunk.length,10);
      assert.equal(page.chunk[0].event_id,duplicate[0].event_id);
      assert.deepEqual(page.state.map(e=>[e.type,e.state_key,e.content.membership]),[['m.room.member','@alice:localhost','join']]);
      await request(range,{token:alice,status:400});
      console.log('PASS: history accepts signed sync boundaries and lazy-loads only the returned senders');
      const older = await request(`${path}/messages?dir=b&from=${encodeURIComponent(tail.prev_batch)}`,{token:bob});
      assert.deepEqual(older.chunk.filter(e=>e.type==='m.room.encrypted').map(e=>e.content.ciphertext),['encrypted-0','first']);
      assert.deepEqual(older.chunk.filter(e=>e.type==='m.room.member' && e.state_key==='@bob:localhost').map(e=>e.content.membership),['join','invite']);
      assert.equal((await request(`/sync?since=${encodeURIComponent(delta.next_batch)}`,{token:bob})).rooms.join[newRoom],undefined);
      const receipt = (token,kind,id,status=200) => request(`${path}/receipt/${kind}/${encodeURIComponent(id)}`,{method:'POST',token,status,body:{}});
      const newest = tail.events.at(-1).event_id;
      if (pushFixture) {
        const getJob = id => JSON.parse(aws('get-item','--table-name',table,'--consistent-read','--key',JSON.stringify({pk:{S:'push-outbox'},sk:{S:id}}))).Item;
        const job = getJob(newest);
        assert.deepEqual(Object.keys(job).sort(),['expires','pk','room_id','seq','sk']);
        assert.equal(job.room_id.S,newRoom);
        assert.equal(getJob(duplicate[0].event_id).sk.S,duplicate[0].event_id);
        console.log('PASS: encrypted room commits queue a single metadata-only push candidate per event');
      }
      const getEvent = (token,id,status=200) => request(`${path}/event/${encodeURIComponent(id)}`,{token,status});
      const indexed = await getEvent(alice,newest);
      assert.equal(indexed.room_id,newRoom);
      assert.equal(indexed.unsigned.transaction_id,'new-8');
      assert.equal((await getEvent(bob,newest)).unsigned,undefined);
      await getEvent(current,newest,403);
      await getEvent(alice,results[0].event_id,404);
      console.log('PASS: direct event lookup is room-scoped and transaction metadata is sender-only');
      await receipt(current,'m.read',newest,403);
      await receipt(alice,'m.read','$missing',404);
      const receiverSince = (await request('/sync',{token:bob})).next_batch;
      await receipt(alice,'m.read',newest);
      await receipt(alice,'m.read',duplicate[0].event_id); // Older receipts cannot roll back progress.
      const beforeMarker = (await request('/sync',{token:alice})).next_batch;
      const markerUrl = `${path}/read_markers`;
      const ownMarker = `/user/%40alice%3Alocalhost${path}/account_data/m.fully_read`;
      await request(markerUrl,{method:'POST',token:alice,body:{'m.fully_read':newest,'m.read.private':'$missing'},status:404});
      await request(ownMarker,{token:alice,status:404});
      await request(markerUrl,{method:'POST',token:alice,body:{'m.fully_read':newest,'m.read.private':newest}});
      assert.deepEqual(await request(ownMarker,{token:alice}),{event_id:newest});
      await request(ownMarker,{token:bob,status:403});
      const markerSync = await request(`/sync?since=${encodeURIComponent(beforeMarker)}`,{token:alice});
      assert.deepEqual(markerSync.rooms.join[newRoom].account_data.events,[{type:'m.fully_read',content:{event_id:newest}}]);
      const recipientReceipt = await request(`/sync?since=${encodeURIComponent(receiverSince)}`,{token:bob});
      const notification = recipientReceipt.rooms.join[newRoom].ephemeral.events.find(e=>e.type==='m.receipt');
      assert.deepEqual(Object.keys(notification.content),[newest]);
      assert.equal(typeof notification.content[newest]['m.read']['@alice:localhost'].ts,'number');
      assert.equal(notification.content[newest]['m.read.private'],undefined);
      assert.equal(recipientReceipt.rooms.join[newRoom].account_data,undefined);
      const own = (await request('/sync',{token:alice})).rooms.join[newRoom].ephemeral.events.find(e=>e.type==='m.receipt');
      assert.equal(typeof own.content[newest]['m.read.private']['@alice:localhost'].ts,'number');
      assert.equal((await request(`/sync?since=${encodeURIComponent(recipientReceipt.next_batch)}`,{token:bob})).rooms.join[newRoom],undefined);
      console.log('PASS: monotonic room receipts, atomic read markers, private isolation and incremental sync');
      const readSlide = {...slidingBody,extensions:{receipts:{enabled:true},account_data:{enabled:true}}};
      const bobRead = await slide(bob,undefined,200,readSlide);
      assert.ok(bobRead.extensions.receipts.rooms[newRoom].content[newest]['m.read']);
      assert.equal(bobRead.extensions.receipts.rooms[newRoom].content[newest]['m.read.private'],undefined);
      assert.ok(!bobRead.extensions.account_data.rooms[newRoom].some(e=>e.type==='m.fully_read'));
      const aliceRead = await slide(alice,undefined,200,readSlide);
      assert.ok(aliceRead.extensions.receipts.rooms[newRoom].content[newest]['m.read.private']);
      assert.deepEqual(aliceRead.extensions.account_data.rooms[newRoom],[{type:'m.fully_read',content:{event_id:newest}}]);
      assert.deepEqual((await slide(alice,aliceRead.pos,200,readSlide)).extensions.receipts.rooms,{});
      console.log('PASS: Sliding Sync receipts and fully-read markers preserve account privacy');
      if (pushFixture) {
        const {dynamoStore} = await import('../workers/push/store.mjs');
        const {resolvePush,stillEligible} = await import('../workers/push/resolve.mjs');
        const store = dynamoStore({table,request:(op,input)=>{
          const command=op.replace(/([a-z])([A-Z])/g,'$1-$2').toLowerCase();
          return JSON.parse(aws(command,'--cli-input-json',JSON.stringify(input)).toString('utf8').trim()||'{}');
        }});
        const plan=()=>resolvePush(newest,{store,server:serverName});
        const [planned]=await plan();
        assert.equal(planned.user,'bob');
        const eligible = async()=> (await plan()).map(job=>job.user);
        assert.deepEqual(await eligible(),['bob']);
        assert.equal(await stillEligible(planned,{store}),true);
        await request(roomRule,{method:'PUT',token:bob,body:{actions:['dont_notify']}});
        assert.deepEqual(await eligible(),[]);
        assert.equal(await stillEligible(planned,{store}),false);
        await request(roomRule,{method:'DELETE',token:bob});
        assert.deepEqual(await eligible(),['bob']);
        const override = `/pushrules/global/override/${encodeURIComponent(newRoom)}`;
        const mute = {conditions:[{kind:'event_match',key:'room_id',pattern:newRoom}],actions:['dont_notify']};
        await request(override,{method:'PUT',token:bob,body:{...mute,conditions:[{...mute.conditions[0],pattern:'*'}]},status:400});
        for (const [route,body] of [[override,mute],[roomRule,{actions:['notify']}]]) {
          assert.equal((await request(route+'?before=.m.rule.master',{method:'PUT',token:bob,body,status:400})).errcode,'M_INVALID_PARAM');
        }
        await request(override,{method:'PUT',token:current,body:mute,status:403});
        await request(roomRule,{method:'PUT',token:bob,body:{actions:['notify']}});
        await request(override,{method:'PUT',token:bob,body:mute});
        const loaded = (await request('/pushrules/',{token:bob})).global.override;
        assert.deepEqual(loaded.find(rule=>rule.rule_id===newRoom),{...mute,rule_id:newRoom,default:false,enabled:true});
        assert.deepEqual(await eligible(),[]);
        assert.equal(await stillEligible(planned,{store}),false);
        await request(override,{method:'DELETE',token:bob});
        await request(roomRule,{method:'DELETE',token:bob});
        assert.deepEqual(await eligible(),['bob']);
        console.log('PASS: Element Web exact-room mute override suppresses push and unmute restores eligibility');
        await request(markerUrl,{method:'POST',token:bob,body:{'m.fully_read':newest}});
        assert.deepEqual(await eligible(),[]);
        assert.equal(await stillEligible(planned,{store}),false);
        await request('/pushers/set',{method:'POST',token:bob,body:{kind:null,app_id:readPusher.app_id,pushkey:readPusher.pushkey}});
        console.log('PASS: push resolver honors persisted room mutes and fully-read markers without gateway traffic');
      }
      await invite(alice,'@charlie:localhost');
      const ignorePath = '/user/%40charlie%3Alocalhost/account_data/m.ignored_user_list';
      await request(ignorePath,{method:'PUT',token:current,body:{ignored_users:{'@alice:localhost':{}}}});
      const hiddenInvite = await slide(current,outsiderList.pos,200,listed);
      assert.equal(hiddenInvite.lists.invites.count,0);
      assert.equal(hiddenInvite.rooms[newRoom],undefined);
      assert.equal((await request('/sync',{token:current})).rooms.invite[newRoom],undefined);
      await request(ignorePath,{method:'PUT',token:current,body:{ignored_users:{}}});
      const listedInvite = await slide(current,hiddenInvite.pos,200,listed);
      assert.equal(listedInvite.lists.invites.count,1);
      assert.deepEqual(listedInvite.lists.invites.ops[0].room_ids,[newRoom]);
      assert.ok(listedInvite.rooms[newRoom].invite_state.some(e=>e.type==='m.room.encryption'));
      assert.equal(listedInvite.rooms[newRoom].timeline,undefined);
      await join(current);
      const listedJoin = await slide(current,listedInvite.pos,200,listed);
      assert.equal(listedJoin.lists.invites.count,0);
      assert.equal(listedJoin.rooms[newRoom].initial,true);
      const members = await request(`${path}/members?membership=join`,{token:bob});
      assert.deepEqual(members.chunk.map(e=>e.state_key).sort(),['@alice:localhost','@bob:localhost','@charlie:localhost']);
      assert.deepEqual((await request(`${path}/members?not_membership=join`,{token:bob})).chunk,[]);
      await stop(); await start();
      for (const token of [alice,bob,current]) {
        assert.ok((await request('/joined_rooms',{token})).joined_rooms.includes(newRoom));
        const entry = (await request('/sync',{token})).rooms.join[newRoom];
        assert.ok(entry.state.events.some(e => e.type==='m.room.encryption' && e.content.algorithm==='m.megolm.v1.aes-sha2'));
      }
      assert.equal((await request(`${path}/messages?dir=b&limit=50`,{token:bob})).chunk.filter(e=>e.type==='m.room.encrypted').length,10);
      assert.deepEqual(await request(accountPath,{token:bob}),{key:'test-key-id'});
      assert.deepEqual(await request(roomData,{token:bob}),{enabled:true});
      console.log('PASS: private account data, concurrent room/global writes, incremental sync and restart');
      console.log('PASS: private rooms, gated membership, ciphertext-only sends, duplicate retry, incremental sync and durable back-pagination');
      const updateState = (token,kind,body,status=200) => request(`${path}/state/${kind}/`,{method:'PUT',token,body,status});
      const priorState = (await request('/sync',{token:bob})).next_batch;
      await updateState(bob,'m.room.name',{name:'Unauthorized name'},403);
      await updateState(alice,'m.room.encryption',{algorithm:'none'},403);
      const [nameEvent,topicEvent] = await Promise.all([updateState(alice,'m.room.name',{name:'New family chat'}),updateState(alice,'m.room.topic',{topic:'Family topic'})]);
      const changedRoom = (await request(`/sync?since=${encodeURIComponent(priorState)}`,{token:bob})).rooms.join[newRoom];
      const afterStateOnly = (await slide(bob,slidingDeltaResponse.pos)).rooms[newRoom];
      assert.equal(afterStateOnly.bump_stamp,slidingDelta.bump_stamp);
      console.log('PASS: Sliding Sync message activity bumps rooms; membership and metadata do not');
      assert.deepEqual(changedRoom.state.events,[]);
      assert.equal(changedRoom.timeline.events.find(e=>e.type==='m.room.name').event_id,nameEvent.event_id);
      assert.equal(changedRoom.timeline.events.find(e=>e.type==='m.room.topic').event_id,topicEvent.event_id);
      const limitOne = encodeURIComponent(JSON.stringify({room:{timeline:{limit:1}}}));
      const limitedState = (await request(`/sync?since=${encodeURIComponent(priorState)}&filter=${limitOne}`,{token:bob})).rooms.join[newRoom];
      assert.equal(limitedState.timeline.limited,true);
      assert.deepEqual(limitedState.state.events.map(e=>e.event_id),[changedRoom.timeline.events[0].event_id]);
      assert.deepEqual(limitedState.timeline.events,[changedRoom.timeline.events[1]]);
      const initialState = (await request(`/sync?filter=${limitOne}`,{token:bob})).rooms.join[newRoom];
      assert.ok(initialState.state.events.some(e=>e.type==='m.room.encryption'));
      const lastState = initialState.timeline.events[0];
      const priorValue = initialState.state.events.find(e=>e.type===lastState.type);
      if (lastState.type==='m.room.name') assert.deepEqual(priorValue.content,{name:'Family chat'});
      else assert.equal(priorValue,undefined);
      console.log('PASS: sync state describes the start of the timeline and includes only state changes hidden by a gap');
      const forward = await request(`${path}/messages?dir=f&limit=2`,{token:bob});
      const forwardNext = await request(`${path}/messages?dir=f&from=${encodeURIComponent(forward.end)}&limit=50`,{token:bob});
      const forwardIds = [...forward.chunk,...forwardNext.chunk].map(e=>e.event_id);
      const backward = await request(`${path}/messages?dir=b&limit=50`,{token:bob});
      assert.deepEqual(forwardIds,backward.chunk.map(e=>e.event_id).reverse());
      assert.deepEqual((await request(`${path}/messages?dir=f&to=${encodeURIComponent(forward.end)}&limit=50`,{token:bob})).chunk,forward.chunk);
      assert.equal(forwardNext.end,undefined);
      console.log('PASS: forward history pagination agrees with backward history and stops at a signed boundary');
      const byTime = (ts,dir,token=bob,status=200) => request(`${path}/timestamp_to_event?ts=${ts}&dir=${dir}`,{prefix:'/_matrix/client/v1',token,status});
      const timelineByTime = [...backward.chunk].reverse().sort((a,b)=>a.origin_server_ts-b.origin_server_ts);
      const point = timelineByTime[Math.floor(timelineByTime.length/2)].origin_server_ts;
      const forwardAt = timelineByTime.find(e=>e.origin_server_ts>=point);
      const backwardAt = timelineByTime.findLast(e=>e.origin_server_ts<=point);
      assert.deepEqual(await byTime(point,'f'),{event_id:forwardAt.event_id,origin_server_ts:point});
      assert.deepEqual(await byTime(point,'b'),{event_id:backwardAt.event_id,origin_server_ts:point});
      await byTime(0,'b',bob,404);
      await byTime(Number.MAX_SAFE_INTEGER,'f',bob,404);
      await byTime(point,'invalid',bob,400);
      console.log('PASS: directional timestamp lookup and boundary handling');
      const context = (token,id,limit,status=200) => request(`${path}/context/${encodeURIComponent(id)}?limit=${limit}`,{token,status});
      const original = await context(bob,duplicate[0].event_id,0);
      assert.equal(original.event.event_id,duplicate[0].event_id);
      assert.deepEqual(original.events_before,[]);
      assert.deepEqual(original.events_after,[]);
      assert.equal(original.state.find(e=>e.type==='m.room.name').content.name,'Family chat');
      assert.equal(original.state.find(e=>e.type==='m.room.topic'),undefined);
      const around = await context(bob,newest,4);
      assert.equal(around.events_before.length+around.events_after.length,4);
      const following = await request(`${path}/messages?dir=f&from=${encodeURIComponent(original.end)}&limit=50`,{token:bob});
      assert.equal(following.chunk[0].content.ciphertext,'encrypted-0');
      assert.ok((await context(bob,nameEvent.event_id,0)).state.some(event=>event.event_id===nameEvent.event_id));
      console.log('PASS: event context uses historical state, bounded surroundings and room-scoped continuation');
      const encodeFilter = value => encodeURIComponent(JSON.stringify(value));
      const filter = encodeFilter({types:['m.room.*'],not_types:['m.room.member','m.room.encrypted'],senders:['@alice:localhost'],contains_url:false});
      const scan = await request(`${path}/messages?dir=b&limit=50&filter=${filter}`,{token:bob});
      assert.deepEqual(scan.chunk.map(e=>e.event_id).sort(),[nameEvent.event_id,topicEvent.event_id].sort());
      const empty = await request(`${path}/messages?dir=f&limit=1&filter=${filter}`,{token:bob});
      assert.deepEqual(empty.chunk,[]);
      assert.ok(empty.end);
      const resumed = await request(`${path}/messages?dir=f&from=${encodeURIComponent(empty.end)}&limit=50&filter=${filter}`,{token:bob});
      assert.deepEqual(resumed.chunk.map(e=>e.event_id).sort(),[nameEvent.event_id,topicEvent.event_id].sort());
      const filtered = await request(`${path}/context/${encodeURIComponent(newest)}?limit=50&filter=${filter}`,{token:bob});
      assert.equal(filtered.event.event_id,newest);
      assert.deepEqual(filtered.events_after.map(e=>e.event_id).sort(),[nameEvent.event_id,topicEvent.event_id].sort());
      assert.ok(!filtered.state.some(e=>e.type==='m.room.member'));
      await request(`${path}/messages?dir=b&filter=%7B`,{token:bob,status:400});
      console.log('PASS: history filters retain the context target and advance pagination across empty pages');
      await stop(); await start();
      assert.deepEqual(await request(`${path}/state/m.room.name`,{token:bob}),{name:'New family chat'});
      assert.deepEqual(await request(`${path}/state/m.room.topic`,{token:bob}),{topic:'Family topic'});
      console.log('PASS: creator-only name and topic changes, concurrent writes, incremental sync and restart');
      await upload(publicKeys('@charlie:localhost',charlieDevice).deviceKeys,200,current);
      const lookupCharlie = () => request('/keys/query',{method:'POST',token:bob,body:{device_keys:{'@charlie:localhost':[]}}});
      assert.ok((await lookupCharlie()).device_keys['@charlie:localhost'][charlieDevice]);
      const action = (token,verb,user,status=200) => request(`${path}/${verb}`,{method:'POST',token,status,body:user ? {user_id:user,reason:'Test moderation'}:{}});
      await action(bob,'kick','@charlie:localhost',403);
      const cryptoBeforeKick = await cryptoSlide(current);
      assert.ok(cryptoBeforeKick.extensions.e2ee.device_lists.changed.includes('@bob:localhost'));
      const beforeKick = (await request('/sync',{token:bob})).next_batch;
      const roster = () => request(`${path}/joined_members`,{token:bob});
      assert.deepEqual(Object.keys((await roster()).joined).sort(),['@alice:localhost','@bob:localhost','@charlie:localhost']);
      await action(alice,'kick','@charlie:localhost');
      const classicAfterKick = await request(`/sync?since=${encodeURIComponent(beforeKick)}`,{token:bob});
      assert.deepEqual(classicAfterKick.device_lists.left,['@charlie:localhost']);
      assert.deepEqual((await request(`/sync?since=${encodeURIComponent(classicAfterKick.next_batch)}`,{token:bob})).device_lists.left,[]);
      const cryptoAfterKick = await cryptoSlide(current,cryptoBeforeKick.extensions.to_device.next_batch,cryptoBeforeKick.pos);
      assert.deepEqual(cryptoAfterKick.extensions.e2ee.device_lists.left.sort(),['@alice:localhost','@bob:localhost']);
      assert.deepEqual(cryptoAfterKick.extensions.e2ee.device_lists.changed,['@charlie:localhost']);
      const listedKick = await slide(current,listedJoin.pos,200,listed);
      assert.equal(listedKick.lists.all.count,0);
      assert.equal(listedKick.rooms[newRoom].membership,'leave');
      assert.equal(listedKick.rooms[newRoom].timeline,undefined);
      assert.deepEqual((await slide(current,listedKick.pos,200,listed)).rooms,{});
      console.log('PASS: Sliding Sync list windows, invite-only previews and join/kick transitions');
      assert.deepEqual(Object.keys((await roster()).joined).sort(),['@alice:localhost','@bob:localhost']);
      const historicalMembers = `${path}/members?membership=join&at=${encodeURIComponent(beforeKick)}`;
      assert.ok((await request(historicalMembers,{token:bob})).chunk.some(e=>e.state_key==='@charlie:localhost'));
      await request(historicalMembers,{token:alice,status:400});
      await request(historicalMembers,{token:current,status:403});
      await request(`${path}/joined_members`,{token:current,status:403});
      const stateAliases=['/state','/state/m.room.encryption','/state/m.room.member/%40bob%3Alocalhost'];
      for (const prefix of [api,'/_matrix/client/r0']) {
        for (const suffix of stateAliases) await request(path+suffix,{prefix,token:current,status:403});
      }
      const combined = await request(`${path}/members?membership=leave&not_membership=leave`,{token:bob});
      assert.equal(combined.chunk.length,3);
      console.log('PASS: current joined roster and signed historical membership respect room access');
      await context(current,newest,4,403);
      await byTime(point,'f',current,403);
      const kicked = await request('/sync',{token:current});
      assert.equal(kicked.rooms.leave[newRoom].timeline.events[0].content.membership,'leave');
      const sinceKick = encodeURIComponent(kicked.next_batch);
      assert.equal((await request(`/sync?since=${sinceKick}`,{token:current})).rooms.leave[newRoom],undefined);
      assert.deepEqual((await lookupCharlie()).device_keys,{});
      await encryptedSend(current,'after-kick','not allowed',403);
      await request(`${path}/messages?dir=b`,{token:current,status:403});
      await action(alice,'ban','@charlie:localhost');
      assert.equal((await request(`/sync?since=${sinceKick}`,{token:current})).rooms.leave[newRoom].timeline.events[0].content.membership,'ban');
      console.log('PASS: incremental sync omits acknowledged invites and leaves but delivers a new membership event');
      await join(current,403);
      await invite(alice,'@charlie:localhost',403);
      await action(alice,'unban','@charlie:localhost');
      await invite(alice,'@charlie:localhost');
      await join(current);
      for (const suffix of stateAliases) await request(path+suffix,{token:current});
      console.log('PASS: private room state aliases deny a kicked member and allow state again only after rejoin');
      const classicAfterRejoin=await request(`/sync?since=${encodeURIComponent(classicAfterKick.next_batch)}`,{token:bob});
      assert.ok(classicAfterRejoin.device_lists.changed.includes('@charlie:localhost'));
      assert.deepEqual(classicAfterRejoin.device_lists.left,[]);
      console.log('PASS: Classic Sync reports lost and rejoined device peers without replay');
      const missedRejoin = await slide(current,listedJoin.pos,200,listed);
      assert.equal(missedRejoin.rooms[newRoom].initial,true,'a missed leave/rejoin must replace the old projection');
      assert.equal(missedRejoin.rooms[newRoom].num_live,0);
      console.log('PASS: Sliding Sync reports lost device peers and resets after a missed rejoin');
      await action(current,'forget',undefined,400);
      await action(current,'leave');
      await action(current,'leave');
      await action(current,'forget');
      await action(current,'forget');
      const forgotten = (await request('/sync',{token:current})).rooms;
      assert.equal(forgotten.join[newRoom],undefined);
      assert.equal(forgotten.leave[newRoom],undefined);
      assert.equal((await slide(current,missedRejoin.pos,200,listed)).rooms[newRoom],undefined);
      assert.equal((await getEvent(bob,newest)).event_id,newest);
      console.log('PASS: forgetting a departed room hides it in both sync modes without removing shared history');
      console.log('PASS: kick, ban, unban, re-invite and leave; removed members lose send, history and peer-key access');
      await request(`${path}/state/m.room.name`,{method:'PUT',token:alice,body:{name:''}});
      const avatar = {url:'mxc://localhost/test-avatar',info:{w:48,h:48,mimetype:'image/png'}};
      await updateState(alice,'m.room.avatar',{url:'https://example.org/test-avatar'},400);
      await updateState(bob,'m.room.avatar',avatar,403);
      const avatarSet = await updateState(alice,'m.room.avatar',avatar);
      await invite(alice,'@charlie:localhost');
      const avatarPreview = (await request('/sync',{token:current})).rooms.invite[newRoom].invite_state.events.find(e=>e.type==='m.room.avatar');
      assert.deepEqual(avatarPreview,{type:'m.room.avatar',state_key:'',sender:'@alice:localhost',content:avatar});
      const summaryFilter = encodeURIComponent(JSON.stringify({room:{timeline:{limit:0},state:{lazy_load_members:true}}}));
      const namedSync = await request(`/sync?filter=${summaryFilter}`,{token:bob});
      const untitled = namedSync.rooms.join[newRoom];
      assert.deepEqual(untitled.summary,{'m.joined_member_count':2,'m.invited_member_count':1,'m.heroes':['@alice:localhost','@charlie:localhost']});
      assert.deepEqual(untitled.timeline.events,[]);
      assert.ok(untitled.state.events.some(e=>e.type==='m.room.member' && e.state_key==='@charlie:localhost'));
      await join(current);
      const updated = (await request(`/sync?since=${encodeURIComponent(namedSync.next_batch)}&filter=${summaryFilter}`,{token:bob})).rooms.join[newRoom];
      assert.equal(updated.summary['m.joined_member_count'],3);
      assert.equal(updated.summary['m.invited_member_count'],0);
      assert.deepEqual(updated.state.events.filter(e=>e.type==='m.room.member' && e.state_key==='@charlie:localhost').map(e=>e.content.membership),['join']);
      const untitledSliding = (await slide(bob)).rooms[newRoom];
      assert.equal(untitledSliding.name,null);
      assert.deepEqual(untitledSliding.heroes.map(hero=>hero.user_id),['@alice:localhost','@charlie:localhost']);
      console.log('PASS: unnamed-room naming members survive lazy sync and membership counts update');
      await updateState(alice,'m.room.avatar',{});
      assert.deepEqual(await request(`${path}/state/m.room.avatar`,{token:bob}),{});
      const pastAvatar = (await context(bob,avatarSet.event_id,0)).state.find(e=>e.type==='m.room.avatar');
      assert.deepEqual(pastAvatar.content,avatar);
      console.log('PASS: room avatar authorization, invite preview, removal and historical state');
      const pins = {pinned:[newest,duplicate[0].event_id]};
      await updateState(bob,'m.room.pinned_events',pins,403);
      await updateState(alice,'m.room.pinned_events',{pinned:[results[0].event_id]},404);
      await updateState(alice,'m.room.pinned_events',{pinned:[newest,newest]},400);
      const pinCursor = (await request('/sync',{token:bob})).next_batch;
      const pinned = await updateState(alice,'m.room.pinned_events',pins);
      assert.deepEqual(await request(`${path}/state/m.room.pinned_events`,{token:bob}),pins);
      const pinSync = (await request(`/sync?since=${encodeURIComponent(pinCursor)}`,{token:bob})).rooms.join[newRoom];
      assert.deepEqual(pinSync.timeline.events.find(e=>e.event_id===pinned.event_id).content,pins);
      await updateState(alice,'m.room.pinned_events',{pinned:[]});
      assert.deepEqual(await request(`${path}/state/m.room.pinned_events`,{token:bob}),{pinned:[]});
      assert.deepEqual((await context(bob,pinned.event_id,0)).state.find(e=>e.type==='m.room.pinned_events').content,pins);
      console.log('PASS: room pins are scoped, authorized, synced and preserved in historical state');
      const ignoredPath = '/user/%40bob%3Alocalhost/account_data/m.ignored_user_list';
      await request(ignoredPath,{method:'PUT',token:bob,body:{ignored_users:{'@alice:localhost':{}}}});
      const ignoredClassic = await request('/sync',{token:bob});
      const ignoredSliding = await slide(bob);
      const muted = await encryptedSend(alice,'ignored-check','hidden test message');
      const visibleState = await updateState(alice,'m.room.topic',{topic:'State remains visible while ignored'});
      const classicDelta = (await request(`/sync?since=${encodeURIComponent(ignoredClassic.next_batch)}`,{token:bob})).rooms.join[newRoom].timeline.events;
      const slidingMuted = (await slide(bob,ignoredSliding.pos)).rooms[newRoom];
      for (const timeline of [classicDelta,slidingMuted.timeline]) {
        assert.ok(!timeline.some(e=>e.event_id===muted.event_id));
        assert.ok(timeline.some(e=>e.event_id===visibleState.event_id));
      }
      assert.equal(slidingMuted.num_live,1);
      console.log('PASS: both sync timelines hide ignored messages but keep state and correct live counts');
      const powerUsers = {'@alice:localhost':100,'@bob:localhost':0};
      await updateState(alice,'m.room.power_levels',{users:powerUsers,events_default:101},400);
      await updateState(alice,'m.room.power_levels',{users:powerUsers,events_default:50});
      await encryptedSend(bob,'below-threshold','not permitted',403);
      await encryptedSend(alice,'above-threshold','permitted');
      await updateState(alice,'m.room.power_levels',{users:powerUsers,events_default:0});
      await encryptedSend(bob,'threshold-reset','permitted again');
      console.log('PASS: encrypted sends respect transactional room power thresholds');
      await request(ignoredPath,{method:'PUT',token:bob,body:{ignored_users:{}}});
      const trusted = (await create({preset:'trusted_private_chat',is_direct:true,invite:['@bob:localhost'],initial_state:[encryption,
        {type:'m.room.guest_access',content:{guest_access:'can_join'}}]})).room_id;
      const trustedPath = `/rooms/${encodeURIComponent(trusted)}`;
      await request(`/join/${encodeURIComponent(trusted)}`,{method:'POST',token:current,body:{},status:403});
      const trustedPreview = (await request('/sync',{token:bob})).rooms.invite[trusted].invite_state.events;
      assert.equal(trustedPreview.find(e=>e.type==='m.room.power_levels').content.users['@bob:localhost'],100);
      assert.equal(trustedPreview.find(e=>e.type==='m.room.member' && e.state_key==='@bob:localhost').content.is_direct,true);
      await request(`/join/${encodeURIComponent(trusted)}`,{method:'POST',token:bob,body:{}});
      await request(`${trustedPath}/state/m.room.topic`,{method:'PUT',token:bob,body:{topic:'Both members can administer this room'}});
      await request(`${trustedPath}/kick`,{method:'POST',token:bob,body:{user_id:'@alice:localhost'},status:403});
      await request(`${trustedPath}/state/m.room.power_levels`,{method:'PUT',token:bob,body:{users:{'@bob:localhost':100}},status:403});
      console.log('PASS: trusted private chat grants initial invitees equal power without allowing peer demotion');
      const [aliceInfo,bobInfo] = await Promise.all([request('/account/whoami',{token:alice}),request('/account/whoami',{token:bob})]);
      const verify = (token,kind,txn,body,status=200,scope=trustedPath) => request(`${scope}/send/${kind}/${txn}`,{method:'PUT',token,body,status});
      const verification = {msgtype:'m.key.verification.request',body:'Key verification request',from_device:aliceInfo.device_id,methods:['m.sas.v1'],to:'@bob:localhost'};
      await verify(alice,'m.room.message','verification-spoof',{...verification,from_device:bobInfo.device_id},400);
      await verify(alice,'m.room.message','verification-outsider',{...verification,to:'@charlie:localhost'},403);
      const trustedSubscription = {conn_id:'verification-activity',room_subscriptions:{[trusted]:{timeline_limit:2,required_state:[]}}};
      const beforeVerification = await slide(bob,undefined,200,trustedSubscription);
      const savedRequest = await verify(alice,'m.room.message','verification-request',verification);
      const afterVerification = (await slide(bob,beforeVerification.pos,200,trustedSubscription)).rooms[trusted];
      assert.deepEqual(afterVerification.timeline.map(event=>event.event_id),[savedRequest.event_id]);
      assert.equal(afterVerification.bump_stamp,beforeVerification.rooms[trusted].bump_stamp);
      console.log('PASS: verification advances the timeline without bumping the room activity order');
      const mislabeled = await fetch(`${base}${api}${trustedPath}/send/m.room.encrypted/non-json`,{method:'PUT',
        headers:{authorization:`Bearer ${alice}`,'content-type':'text/plain'},
        body:JSON.stringify({algorithm:'m.megolm.v1.aes-sha2',session_id:'test',ciphertext:'opaque'}),signal:AbortSignal.timeout(10000)});
      assert.equal(mislabeled.status,415);
      await mislabeled.body?.cancel();
      const ready = {from_device:bobInfo.device_id,methods:['m.sas.v1'],'m.relates_to':{rel_type:'m.reference',event_id:savedRequest.event_id}};
      await verify(bob,'m.key.verification.ready','verification-wrong-room',ready,404,path);
      await verify(bob,'m.key.verification.ready','verification-invalid-relation',{...ready,'m.relates_to':{...ready['m.relates_to'],rel_type:'m.annotation'}},400);
      const savedReady = await verify(bob,'m.key.verification.ready','verification-ready',ready);
      const secondAlice = await login('alice',passwords.alice);
      assert.notEqual(secondAlice.device_id,aliceInfo.device_id);
      const cancel = {code:'m.user',reason:'Cancelled','m.relates_to':ready['m.relates_to']};
      await verify(secondAlice.access_token,'m.key.verification.cancel','verification-other-initiator-device',cancel,403);
      const otherBob = await login('bob',passwords.bob);
      await verify(otherBob.access_token,'m.key.verification.ready','verification-other-responder-ready',{...ready,from_device:otherBob.device_id},403);
      await verify(otherBob.access_token,'m.key.verification.cancel','verification-other-responder-cancel',cancel,403);
      const race = await verify(alice,'m.room.message','verification-race',verification);
      const raced = await Promise.all([bob,otherBob.access_token].map((token,index)=>fetch(`${base}${api}${trustedPath}/send/m.key.verification.ready/ready-race-${index}`,{
        method:'PUT',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},signal:AbortSignal.timeout(10000),
        body:JSON.stringify({...ready,from_device:index?otherBob.device_id:bobInfo.device_id,'m.relates_to':{rel_type:'m.reference',event_id:race.event_id}}),
      })));
      assert.deepEqual(raced.map(response=>response.status).sort(),[200,403]);
      await Promise.all(raced.map(response=>response.body?.cancel()));
      const declined = await verify(alice,'m.room.message','verification-decline',verification);
      const declinedRelation = {rel_type:'m.reference',event_id:declined.event_id};
      await verify(bob,'m.key.verification.cancel','verification-decline-before-ready',{...cancel,'m.relates_to':declinedRelation});
      await verify(otherBob.access_token,'m.key.verification.ready','verification-ready-after-decline',{
        ...ready,from_device:otherBob.device_id,'m.relates_to':declinedRelation,
      },403);
      console.log('PASS: declining an unaccepted verification request blocks later acceptance from another device');
      await verify(alice,'m.key.verification.ready','verification-initiator-ready',{...ready,from_device:aliceInfo.device_id},403);
      const ref = {'m.relates_to':ready['m.relates_to']};
      for (const [kind,body] of [['key',{key:'bad'}],['mac',{keys:'bad',mac:{}}],['accept',{method:'m.sas.v1'}],['cancel',{code:'m.user'}]]) {
        await verify(bob,`m.key.verification.${kind}`,`malformed-verification-${kind}`,{...body,...ref},400);
      }
      const canceled = await verify(bob,'m.key.verification.cancel','verification-end-accepted',cancel);
      assert.deepEqual(await verify(bob,'m.key.verification.cancel','verification-end-accepted',cancel),canceled);
      await verify(alice,'m.key.verification.done','verification-done-after-cancel',{'m.relates_to':ready['m.relates_to']},403);
      await verify(bob,'m.key.verification.key','verification-key-after-cancel',{key:Buffer.alloc(32).toString('base64'),'m.relates_to':ready['m.relates_to']},403);
      console.log('PASS: a cancelled verification cannot continue, and transaction retries are idempotent');
      const completed = await verify(alice,'m.room.message','verification-complete-request',verification);
      const done = {'m.relates_to':{rel_type:'m.reference',event_id:completed.event_id}};
      await verify(bob,'m.key.verification.ready','verification-complete-ready',{...ready,...done});
      const aliceDone = await verify(alice,'m.key.verification.done','verification-done-alice',done);
      await verify(alice,'m.key.verification.done','verification-done-alice-again',done,403);
      await verify(bob,'m.key.verification.done','verification-done-bob',done);
      assert.deepEqual(await verify(alice,'m.key.verification.done','verification-done-alice',done),aliceDone);
      await verify(bob,'m.key.verification.cancel','verification-cancel-completed',{...cancel,...done},403);
      console.log('PASS: both devices must finish verification before the exchange is closed');
      const privatePk = `private#${trusted}`;
      const readRow = sk => JSON.parse(aws('get-item','--table-name',table,'--consistent-read','--key',JSON.stringify({pk:{S:privatePk},sk:{S:sk}}))).Item;
      const claim = readRow(`verification#${race.event_id}`);
      assert.ok(Number(claim.expires.N)>Date.now()/1000);
      const stale = await verify(alice,'m.room.message','verification-old',verification);
      const index = readRow(`id#${stale.event_id}`);
      const staleRow = readRow(`event#${index.seq.N.padStart(20,'0')}`);
      const staleEvent = JSON.parse(staleRow.json.S);
      staleEvent.origin_server_ts = Date.now()-11*60*1000;
      staleRow.json.S = JSON.stringify(staleEvent);
      aws('put-item','--table-name',table,'--item',JSON.stringify(staleRow));
      await verify(bob,'m.key.verification.ready','verification-expired',{...ready,'m.relates_to':{rel_type:'m.reference',event_id:stale.event_id}},403);
      console.log('PASS: expired room verification requests reject late accepts independently of TTL cleanup');
      const qrStart = {from_device:bobInfo.device_id,method:'m.reciprocate.v1','m.relates_to':ready['m.relates_to']};
      for (const secret of ['not a base64 secret','YQ']) {
        await verify(bob,'m.key.verification.start','invalid-qr-secret',{...qrStart,secret},400);
      }
      await verify(bob,'m.key.verification.start','invalid-qr-device',{...qrStart,from_device:aliceInfo.device_id,secret:'AQIDBAUGBwg'},400);
      const wire = (await request(`${trustedPath}/messages?dir=b&limit=50`,{token:alice})).chunk;
      assert.deepEqual(wire.find(e=>e.event_id===savedReady.event_id).content,ready);
      console.log('PASS: in-room key verification controls are delivered and bound to local parties, device and room');
      const redact = (token,id,txn,status=200) => request(`${path}/redact/${encodeURIComponent(id)}/${txn}`,{method:'PUT',token,status,body:{reason:'test redaction'}});
      const target = await encryptedSend(alice,'redaction-target','remove this ciphertext');
      await redact(bob,target.event_id,'disallowed',403);
      await redact(alice,results[0].event_id,'foreign-room',404);
      await redact(alice,nameEvent.event_id,'state-event',400);
      const preRedaction = (await request('/sync',{token:bob})).next_batch;
      const [redacted,retried] = await Promise.all([redact(alice,target.event_id,'own-event'),redact(alice,target.event_id,'own-event')]);
      assert.deepEqual(redacted,retried);
      const stripped = await getEvent(alice,target.event_id);
      assert.deepEqual(stripped.content,{});
      assert.equal(stripped.unsigned.transaction_id,'redaction-target');
      assert.equal(stripped.unsigned.redacted_because.event_id,redacted.event_id);
      const recipient = await getEvent(bob,target.event_id);
      assert.equal(recipient.unsigned.transaction_id,undefined);
      assert.deepEqual(recipient.content,{});
      const redactionDelta = (await request(`/sync?since=${encodeURIComponent(preRedaction)}`,{token:bob})).rooms.join[newRoom].timeline.events;
      assert.deepEqual(redactionDelta.map(e=>[e.type,e.redacts]),[['m.room.redaction',target.event_id]]);
      const memberMessage = await encryptedSend(bob,'moderation-target','moderator may remove');
      const react = (token,id,txn,status=200,extra={}) => request(`${path}/send/m.reaction/${txn}`,{method:'PUT',token,status,
        body:{'m.relates_to':{rel_type:'m.annotation',event_id:id,key:'👍'},...extra}});
      await react(bob,target.event_id,'react-to-redacted',400);
      await react(bob,results[0].event_id,'react-to-other-room',404);
      await react(bob,memberMessage.event_id,'react-with-body',400,{body:'plaintext is not a reaction'});
      await request(`${trustedPath}/send/m.reaction/react-as-outsider`,{method:'PUT',token:current,status:403,
        body:{'m.relates_to':{rel_type:'m.annotation',event_id:memberMessage.event_id,key:'👍'}}});
      const reactionCursor = (await request('/sync',{token:alice})).next_batch;
      const [reaction,replayReaction] = await Promise.all([react(bob,memberMessage.event_id,'reaction'),react(bob,memberMessage.event_id,'reaction')]);
      assert.deepEqual(reaction,replayReaction);
      const reactionDelta = (await request(`/sync?since=${encodeURIComponent(reactionCursor)}`,{token:alice})).rooms.join[newRoom].timeline.events;
      assert.deepEqual(reactionDelta.map(e=>[e.event_id,e.type,e.content['m.relates_to']]),[[reaction.event_id,'m.reaction',
        {rel_type:'m.annotation',event_id:memberMessage.event_id,key:'👍'}]]);
      assert.equal((await react(bob,memberMessage.event_id,'duplicate-annotation',400)).errcode,'M_DUPLICATE_ANNOTATION');
      const otherReactionDevice = await login('bob',passwords.bob);
      assert.equal((await react(otherReactionDevice.access_token,memberMessage.event_id,'duplicate-other-device',400)).errcode,'M_DUPLICATE_ANNOTATION');
      const secondReaction = await react(alice,memberMessage.event_id,'second-reaction');
      // Target removal does not disturb the room sequence or its relation cursor.
      const relatedPath = `${path}/relations/${encodeURIComponent(memberMessage.event_id)}`;
      const relations = (suffix='',token=alice,status=200) => request(relatedPath+suffix,{prefix:'/_matrix/client/v1',token,status});
      const firstPage = await relations('/m.annotation/m.reaction?dir=f&limit=1');
      assert.equal(firstPage.chunk[0].event_id,reaction.event_id);
      assert.equal(firstPage.chunk[0].room_id,newRoom);
      assert.deepEqual((await relations(`?dir=f&from=${encodeURIComponent(firstPage.next_batch)}`)).chunk.map(e=>e.event_id),[secondReaction.event_id]);
      await relations(`?dir=f&from=${encodeURIComponent(firstPage.next_batch)}`,bob,400);
      assert.deepEqual((await relations('/m.replace')).chunk,[]);
      await redact(bob,reaction.event_id,'remove-reaction');
      const hiddenPage = await relations('?dir=f&limit=1');
      assert.deepEqual(hiddenPage.chunk,[]);
      assert.ok(hiddenPage.next_batch);
      assert.deepEqual((await relations(`?dir=f&from=${encodeURIComponent(hiddenPage.next_batch)}`)).chunk.map(e=>e.event_id),[secondReaction.event_id]);
      assert.deepEqual((await getEvent(alice,reaction.event_id)).content,{});
      const reapplied = await Promise.all([bob,otherReactionDevice.access_token].map((token,index)=>fetch(`${base}${api}${path}/send/m.reaction/reapply-${index}`,{
        method:'PUT',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},signal:AbortSignal.timeout(10000),
        body:JSON.stringify({'m.relates_to':{rel_type:'m.annotation',event_id:memberMessage.event_id,key:'👍'}}),
      })));
      assert.deepEqual(reapplied.map(response=>response.status).sort(),[200,400]);
      assert.notEqual((await reapplied.find(response=>response.ok).json()).event_id,reaction.event_id);
      assert.equal((await reapplied.find(response=>!response.ok).json()).errcode,'M_DUPLICATE_ANNOTATION');
      console.log('PASS: duplicate annotations are blocked across devices until the original reaction is redacted');
      console.log('PASS: encrypted rooms deliver scoped reactions and let senders remove them');
      await redact(alice,memberMessage.event_id,'moderate');
      assert.deepEqual((await context(bob,memberMessage.event_id,0)).event.content,{});
      assert.deepEqual((await relations()).chunk,[]);
      console.log('PASS: reaction pagination skips redactions and does not expose children of a redacted parent');
      const editTarget = await encryptedSend(alice,'edit-target','original opaque ciphertext');
      const edit = (token,id,txn,status=200) => request(`${path}/send/m.room.encrypted/${txn}`,{method:'PUT',token,status,
        body:{algorithm:'m.megolm.v1.aes-sha2',session_id:'test',ciphertext:'edited opaque ciphertext','m.relates_to':{rel_type:'m.replace',event_id:id}}});
      await edit(bob,editTarget.event_id,'edit-other-user',403);
      await edit(alice,target.event_id,'edit-redacted',400);
      const edited = await edit(alice,editTarget.event_id,'edit-own-event');
      await edit(alice,edited.event_id,'edit-an-edit',400);
      const edits = await request(`${path}/relations/${encodeURIComponent(editTarget.event_id)}/m.replace/m.room.encrypted`,{prefix:'/_matrix/client/v1',token:bob});
      assert.deepEqual(edits.chunk.map(e=>[e.event_id,e.content.ciphertext]),[[edited.event_id,'edited opaque ciphertext']]);
      const secondEdit = await edit(alice,editTarget.event_id,'a-newer-own-edit');
      const withEdit = await getEvent(bob,editTarget.event_id);
      assert.equal(withEdit.content.ciphertext,'original opaque ciphertext');
      assert.equal(withEdit.unsigned['m.relations']['m.replace'].event_id,secondEdit.event_id);
      const editBoundary = (await context(bob,editTarget.event_id,0)).start;
      const tinyHistory = await request(`${path}/messages?dir=f&limit=1&from=${encodeURIComponent(editBoundary)}`,{token:bob});
      assert.deepEqual(tinyHistory.chunk.map(event=>event.event_id),[editTarget.event_id]);
      assert.equal(tinyHistory.chunk[0].unsigned['m.relations']['m.replace'].event_id,secondEdit.event_id);
      console.log('PASS: paginated history bundles an edit even when the replacement is outside the returned window');
      const limitThree = encodeURIComponent(JSON.stringify({room:{timeline:{limit:3}}}));
      const classicBundle = (await request(`/sync?filter=${limitThree}`,{token:bob})).rooms.join[newRoom].timeline;
      const slideBundle = (await slide(bob,undefined,200,{room_subscriptions:{[newRoom]:{timeline_limit:3,required_state:[]}}})).rooms[newRoom];
      for (const [limited,events] of [[classicBundle.limited,classicBundle.events],[slideBundle.limited,slideBundle.timeline]]) {
        assert.equal(limited,true);
        const replacement = events.find(event=>event.event_id===editTarget.event_id).unsigned['m.relations']['m.replace'];
        assert.equal(replacement.event_id,secondEdit.event_id);
        assert.equal(replacement.room_id,undefined);
      }
      console.log('PASS: limited classic and Sliding Sync timelines bundle edits without nested room IDs');
      await redact(alice,secondEdit.event_id,'redact-newest-edit');
      assert.equal((await context(bob,editTarget.event_id,0)).event.unsigned['m.relations']['m.replace'].event_id,edited.event_id);
      await redact(alice,edited.event_id,'redact-edit');
      assert.equal((await getEvent(bob,editTarget.event_id)).unsigned?.['m.relations']?.['m.replace'],undefined);
      console.log('PASS: event lookup bundles the latest surviving encrypted edit without rewriting the original');
      assert.deepEqual((await request(`${path}/relations/${encodeURIComponent(editTarget.event_id)}/m.replace`,{prefix:'/_matrix/client/v1',token:bob})).chunk,[]);
      console.log('PASS: encrypted edits retain opaque bodies, are scoped to the original sender and disappear from relations when redacted');
      const replyInThread = (token,root,reply,txn,status=200,rel_type='m.thread') => request(`${path}/send/m.room.encrypted/${txn}`,{method:'PUT',token,status,
        body:{algorithm:'m.megolm.v1.aes-sha2',session_id:'test',ciphertext:'opaque threaded reply',
          'm.relates_to':{rel_type,event_id:root,is_falling_back:true,'m.in_reply_to':{event_id:reply}}}});
      const threadRoot = await encryptedSend(alice,'thread-root','opaque root ciphertext');
      const threadFirst = await replyInThread(bob,threadRoot.event_id,threadRoot.event_id,'thread-first',200,'io.element.thread');
      const threadSecond = await replyInThread(alice,threadRoot.event_id,threadFirst.event_id,'thread-second');
      await replyInThread(alice,threadFirst.event_id,threadFirst.event_id,'nested-thread',400);
      await replyInThread(alice,threadRoot.event_id,editTarget.event_id,'wrong-thread-reply',400);
      await replyInThread(alice,results[0].event_id,results[0].event_id,'foreign-thread',404);
      const threadPage = () => request(`${path}/relations/${encodeURIComponent(threadRoot.event_id)}/m.thread?dir=f`,{prefix:'/_matrix/client/v1',token:bob});
      const mixedThread = (await threadPage()).chunk;
      assert.deepEqual(mixedThread.map(e=>e.event_id),[threadFirst.event_id,threadSecond.event_id]);
      assert.deepEqual(mixedThread.map(e=>e.content['m.relates_to'].rel_type),['io.element.thread','m.thread']);
      await redact(bob,threadFirst.event_id,'redact-thread-reply');
      assert.deepEqual((await threadPage()).chunk.map(e=>e.event_id),[threadSecond.event_id]);
      const afterThreadRedaction = await replyInThread(alice,threadRoot.event_id,threadFirst.event_id,'thread-after-redacted-anchor');
      assert.deepEqual((await threadPage()).chunk.map(e=>e.event_id),[threadSecond.event_id,afterThreadRedaction.event_id]);
      await replyInThread(alice,editTarget.event_id,threadFirst.event_id,'thread-redacted-anchor-wrong-root',400);
      assert.deepEqual((await getEvent(alice,threadFirst.event_id)).content,{});
      console.log('PASS: a redacted fallback anchor still routes replies only to its original thread');
      console.log('PASS: encrypted thread replies page in order and cannot attach to another room or thread');
      const threadedRead = (token,kind,id,thread_id,status=200) => request(`${path}/receipt/${kind}/${encodeURIComponent(id)}`,{
        method:'POST',token,status,body:{thread_id},
      });
      await threadedRead(bob,'m.read',threadSecond.event_id,'main',400);
      await threadedRead(bob,'m.read',threadSecond.event_id,editTarget.event_id,400);
      await threadedRead(bob,'m.read',threadRoot.event_id,'main');
      await threadedRead(bob,'m.read',threadSecond.event_id,threadRoot.event_id);
      await threadedRead(bob,'m.read',threadFirst.event_id,threadRoot.event_id); // valid redacted reply, cannot rewind
      await threadedRead(bob,'m.read.private',threadSecond.event_id,threadRoot.event_id);
      const threadReceipts = async token => (await request('/sync',{token})).rooms.join[newRoom].ephemeral.events.find(e=>e.type==='m.receipt').content;
      const publicReads = await threadReceipts(alice);
      assert.equal(publicReads[threadRoot.event_id]['m.read']['@bob:localhost'].thread_id,'main');
      assert.equal(publicReads[threadSecond.event_id]['m.read']['@bob:localhost'].thread_id,threadRoot.event_id);
      assert.equal(publicReads[threadSecond.event_id]['m.read.private'],undefined);
      const ownReads = await threadReceipts(bob);
      assert.equal(ownReads[threadSecond.event_id]['m.read.private']['@bob:localhost'].thread_id,threadRoot.event_id);
      await threadedRead(bob,'m.fully_read',threadSecond.event_id,threadRoot.event_id,400);
      await threadedRead(bob,'m.fully_read',threadSecond.event_id,undefined);
      console.log('PASS: main timeline and thread receipts advance independently and private thread receipts stay private');
      await threadedRead(alice,'m.read',threadRoot.event_id,undefined);
      await threadedRead(alice,'m.read',threadRoot.event_id,'main');
      await threadedRead(alice,'m.read',threadRoot.event_id,threadRoot.event_id);
      const collided = await request('/sync',{token:bob});
      const scopes = collided.rooms.join[newRoom].ephemeral.events.filter(e=>e.type==='m.receipt')
        .map(e=>e.content[threadRoot.event_id]?.['m.read']?.['@alice:localhost']).filter(Boolean).map(e=>e.thread_id??'unthreaded');
      assert.deepEqual(new Set(scopes),new Set(['unthreaded','main',threadRoot.event_id]));
      const receiptReplay = await request(`/sync?since=${encodeURIComponent(collided.next_batch)}`,{token:bob});
      assert.ok(!receiptReplay.rooms.join[newRoom]?.ephemeral?.events.some(e=>e.type==='m.receipt'));
      console.log('PASS: classic sync preserves colliding thread receipt scopes without repeating unchanged receipts');
      const collisionSlide = {...slidingBody,extensions:{receipts:{enabled:true}}};
      const poll = pos=>slide(bob,pos,200,collisionSlide);
      const firstFrame = await poll();
      const nextFrame = await poll(firstFrame.pos);
      assert.deepEqual(await poll(firstFrame.pos),nextFrame,'retry must return the same pending receipt frame');
      const lastFrame = await poll(nextFrame.pos);
      const frameScopes = [firstFrame,nextFrame,lastFrame].map(frame=>frame.extensions.receipts.rooms[newRoom].content[threadRoot.event_id]['m.read']['@alice:localhost'].thread_id??'unthreaded');
      assert.deepEqual(new Set(frameScopes),new Set(['unthreaded','main',threadRoot.event_id]));
      assert.deepEqual((await poll(lastFrame.pos)).extensions.receipts.rooms,{});
      console.log('PASS: Sliding Sync delivers colliding receipt scopes across retry-safe cursor frames');
      await react(bob,threadRoot.event_id,'reaction-on-thread-root');
      await edit(alice,threadRoot.event_id,'edit-thread-root');
      await redact(alice,threadRoot.event_id,'redact-thread-root');
      assert.deepEqual((await getEvent(bob,threadRoot.event_id)).content,{});
      const survivingReplies = [threadSecond.event_id,afterThreadRedaction.event_id];
      assert.deepEqual((await threadPage()).chunk.map(e=>e.event_id),survivingReplies);
      const rootRelations = `${path}/relations/${encodeURIComponent(threadRoot.event_id)}`;
      assert.deepEqual((await request(`${rootRelations}?dir=f`,{prefix:'/_matrix/client/v1',token:bob})).chunk.map(e=>e.event_id),survivingReplies);
      assert.deepEqual((await request(`${rootRelations}/m.annotation`,{prefix:'/_matrix/client/v1',token:bob})).chunk,[]);
      assert.deepEqual((await request(`${rootRelations}/m.replace`,{prefix:'/_matrix/client/v1',token:bob})).chunk,[]);
      console.log('PASS: redacting a thread root preserves existing replies but hides its edits and reactions');
      const continued = await replyInThread(bob,threadRoot.event_id,afterThreadRedaction.event_id,'reply-after-root-redaction');
      assert.deepEqual((await threadPage()).chunk.map(e=>e.event_id),[...survivingReplies,continued.event_id]);
      await replyInThread(alice,target.event_id,target.event_id,'start-thread-on-redacted-message',400);
      await replyInThread(alice,threadFirst.event_id,threadFirst.event_id,'start-thread-on-redacted-reply',400);
      console.log('PASS: a redacted root permits replies only if the thread already existed');
      const threadEdit = await edit(alice,afterThreadRedaction.event_id,'edit-thread-reply');
      const pageWithEdits = await threadPage();
      const revisedReply = pageWithEdits.chunk.find(e=>e.event_id===afterThreadRedaction.event_id);
      assert.equal(revisedReply.unsigned['m.relations']['m.replace'].event_id,threadEdit.event_id);
      assert.ok(!pageWithEdits.chunk.some(e=>e.event_id===threadEdit.event_id));
      const reactionToEdit = await react(bob,threadEdit.event_id,'reaction-in-thread');
      for (const id of [threadEdit.event_id,reactionToEdit.event_id]) {
        await threadedRead(bob,'m.read',id,'main',400);
        await threadedRead(bob,'m.read',id,threadRoot.event_id);
      }
      await redact(bob,reactionToEdit.event_id,'remove-thread-reaction');
      const inheritedReceipt = (await threadReceipts(alice))[reactionToEdit.event_id]['m.read']['@bob:localhost'];
      assert.equal(inheritedReceipt.thread_id,threadRoot.event_id);
      console.log('PASS: edits and reactions to threaded messages inherit the thread receipt scope');
      await redact(alice,threadEdit.event_id,'redact-thread-edit');
      const restoredReply = (await threadPage()).chunk.find(e=>e.event_id===afterThreadRedaction.event_id);
      assert.equal(restoredReply.unsigned?.['m.relations']?.['m.replace'],undefined);
      console.log('PASS: thread relation pages bundle replacements while omitting redacted edits');
      const summary = (await getEvent(bob,threadRoot.event_id)).unsigned['m.relations']['m.thread'];
      assert.equal(summary.count,3);
      assert.equal(summary.latest_event.event_id,continued.event_id);
      assert.equal(summary.latest_event.room_id,newRoom);
      assert.equal(summary.current_user_participated,true);
      const nonParticipant = (await getEvent(current,threadRoot.event_id)).unsigned['m.relations']['m.thread'];
      assert.equal(nonParticipant.current_user_participated,false);
      await request(ignoredPath,{method:'PUT',token:bob,body:{ignored_users:{'@alice:localhost':{}}}});
      const scopedSummary = (await context(bob,threadRoot.event_id,0)).event.unsigned['m.relations']['m.thread'];
      assert.equal(scopedSummary.count,1);
      assert.equal(scopedSummary.latest_event.event_id,continued.event_id);
      await request(ignoredPath,{method:'PUT',token:bob,body:{ignored_users:{}}});
      console.log('PASS: thread bundles report the latest visible reply, count and participation on lookup and context');
      const laterRoot = await encryptedSend(alice,'thread-list-root','another opaque root');
      await replyInThread(alice,laterRoot.event_id,laterRoot.event_id,'thread-list-reply');
      const threads = (query='',token=bob,status=200) => request(`${path}/threads${query}`,{prefix:'/_matrix/client/v1',token,status});
      const previewEdit = await edit(bob,continued.event_id,'edit-latest-thread-reply');
      const beforePreviewRedaction = (await threads()).chunk.find(e=>e.event_id===threadRoot.event_id);
      const nestedPreviewEdit = beforePreviewRedaction.unsigned['m.relations']['m.thread'].latest_event.unsigned['m.relations']['m.replace'];
      assert.equal(nestedPreviewEdit.event_id,previewEdit.event_id);
      assert.equal(nestedPreviewEdit.room_id,newRoom);
      await redact(bob,previewEdit.event_id,'delete-thread-preview-edit');
      const afterPreviewRedaction = (await threads()).chunk.find(e=>e.event_id===threadRoot.event_id);
      assert.equal(afterPreviewRedaction.unsigned['m.relations']['m.thread'].latest_event.unsigned?.['m.relations']?.['m.replace'],undefined);
      console.log('PASS: thread previews carry the latest reply’s surviving encrypted edit');
      const newestThread = await threads('?limit=1');
      assert.deepEqual(newestThread.chunk.map(e=>e.event_id),[laterRoot.event_id]);
      assert.ok(newestThread.next_batch);
      const earlier = `?from=${encodeURIComponent(newestThread.next_batch)}`;
      await threads(earlier,alice,400);
      await threads('?limit=0',bob,400);
      await replyInThread(bob,threadRoot.event_id,continued.event_id,'bump-older-thread');
      assert.deepEqual((await threads(earlier)).chunk.map(e=>e.event_id),[threadRoot.event_id]);
      assert.deepEqual((await threads()).chunk.map(e=>e.event_id),[threadRoot.event_id,laterRoot.event_id]);
      assert.deepEqual((await threads('?include=participated')).chunk.map(e=>e.event_id),[threadRoot.event_id]);
      console.log('PASS: thread directory orders roots by recent replies and preserves a paginated snapshot');
      console.log('PASS: authorized message redaction is transactional, idempotent and visible in sync and history');
      const beforeDiscovery = await (await fetch(`${base}/_matrix/client/versions`)).json();
      if (!advertiseSliding) assert.equal(beforeDiscovery.unstable_features?.['org.matrix.simplified_msc3575'],undefined);
      await stop(); disableFixture = true; advertiseFamilySliding = true; await start();
      const afterDiscovery = await (await fetch(`${base}/_matrix/client/versions`)).json();
      assert.equal(afterDiscovery.unstable_features['org.matrix.simplified_msc3575'],true);
      assert.deepEqual(afterDiscovery.versions,beforeDiscovery.versions);
      if (!advertiseSliding) {
        const wellKnown = await (await fetch(`${base}/.well-known/matrix/client`)).json();
        assert.equal(wellKnown['m.homeserver'].base_url,`https://${serverName}`);
      }
      console.log('PASS: family Sliding Sync opt-in advertises only the unstable profile and keeps HTTPS discovery');
      assert.ok(!(await request('/joined_rooms',{token:bob})).joined_rooms.includes(room));
      const noFixture = await request('/sync',{token:bob});
      assert.equal(noFixture.rooms.join[room],undefined);
      assert.ok(noFixture.rooms.join[newRoom]);
      await request(`${roomPath}/messages?dir=b`,{token:bob,status:403});
      console.log('PASS: managed homeservers can disable the built-in test room without disabling private rooms');
      const registration={username:'unprovisioned-fixture',password:passwords.alice,auth:{type:'m.login.dummy'}};
      for (const prefix of [api,'/_matrix/client/r0']) {
        for (const kind of ['user','guest']) {
          const denied=await request(`/register?kind=${kind}`,{prefix,method:'POST',body:registration,status:403});
          assert.equal(denied.errcode,'M_FORBIDDEN');
        }
      }
      assert.equal((await request('/register',{method:'POST',token:bob,body:registration,status:403})).errcode,'M_FORBIDDEN');
      await login(registration.username,registration.password,403);
      for (const [prefix,path] of [['/_matrix/federation/v1','/version'],['/_matrix/key/v2','/server'],['/.well-known/matrix','/server'],[api,'/publicRooms']]) {
        assert.equal((await request(path,{prefix,status:404})).errcode,'M_UNRECOGNIZED');
      }
      console.log('PASS: managed homeserver rejects signup and guests and exposes no public directory or federation discovery');
      const probeDir = mkdtempSync(resolve('artifacts/restore-check-'));
      try {
        const copy = `${table}-restore-check`;
        aws('create-table','--table-name',copy,'--attribute-definitions','AttributeName=pk,AttributeType=S','AttributeName=sk,AttributeType=S',
          '--key-schema','AttributeName=pk,KeyType=HASH','AttributeName=sk,KeyType=RANGE','--billing-mode','PAY_PER_REQUEST');
        const keys = [{pk:'roster',sk:'bob'},{pk:`private#${newRoom}`,sk:'head'},{pk:`private#${newRoom}`,sk:`id#${newest}`}];
        const manifest = `${probeDir}/manifest.json`;
        const probes = `${probeDir}/keys.json`;
        writeFileSync(probes,JSON.stringify(keys));
        const check = (...args) => execFileSync(process.execPath,['scripts/check-matrix-restore.mjs',...args],{env:localAws,encoding:'utf8',timeout:30000});
        check('capture',table,manifest,probes);
        for (const {pk,sk} of keys) {
          const {Item} = JSON.parse(aws('get-item','--table-name',table,'--consistent-read','--key',JSON.stringify({pk:{S:pk},sk:{S:sk}})));
          aws('put-item','--table-name',copy,'--item',JSON.stringify(Item));
        }
        assert.match(check('verify',copy,manifest),/PASS: 3 restored DynamoDB probes/);
        const key = Object.fromEntries(Object.entries(keys.at(-1)).map(([field,value])=>[field,{S:value}]));
        aws('delete-item','--table-name',copy,'--key',JSON.stringify(key));
        assert.throws(()=>check('verify',copy,manifest),error=>error.stderr.includes('Missing probe 3'));
        console.log('PASS: restore checker verifies copied room and roster probes and rejects missing data');
      } finally { rmSync(probeDir,{recursive:true,force:true}); }
      const manyRooms=[];
      for(let i=0;i<26;i++) manyRooms.push((await request('/createRoom',{method:'POST',token:current,body:{name:`Page test ${i}`}})).room_id);
      const discovered=new Set((await request('/joined_rooms',{token:current})).joined_rooms);
      assert.ok(manyRooms.every(id=>discovered.has(id)));
      const pageSync=await request('/sync',{token:current});
      assert.ok(manyRooms.every(id=>Object.hasOwn(pageSync.rooms.join,id)));
      await request('/sync?since='+encodeURIComponent(pageSync.next_batch),{token:current});
      console.log('PASS: creation, discovery and classic sync across membership pages');
      await stop(); disableFixture = false; advertiseFamilySliding = false; await start();
    }
    const other = (await login('charlie',reset)).access_token;
    const newPassword = randomBytes(24).toString('base64url');
    const change = (token,body,status) => request('/account/password',{method:'POST',token,body,status});
    const challenge = await change(current,{new_password:newPassword},401);
    assert.deepEqual(challenge.flows,[{stages:['m.login.password']}]);
    const auth = {type:'m.login.password',session:challenge.session,identifier:{type:'m.id.user',user:'@charlie:localhost'},password:reset};
    await change(other,{new_password:newPassword,auth},401);
    await change(current,{new_password:newPassword,auth:{...auth,password:'wrong'}},401);
    await change(current,{new_password:newPassword+'different',auth},401);
    await change(current,{new_password:newPassword,auth},200);
    await change(current,{new_password:newPassword,auth},401);
    await request('/account/whoami',{token:other,status:401});
    await request('/account/whoami',{token:current});
    await login('charlie',reset,403);
    const disposable = (await login('charlie',newPassword)).access_token;
    await request('/logout',{token:disposable,method:'POST'});
    await request('/account/whoami',{token:disposable,status:401});
    await request('/account/whoami',{token:current});
    const lost = await login('charlie',newPassword);
    if (pushFixture) {
      await request('/pushers/set',{method:'POST',token:lost.access_token,body:{kind:'http',app_id:'test.android',pushkey:'local-revocation-test',app_display_name:'Test',device_display_name:'Lost device',lang:'en',data:{url:gateway,format:'event_id_only'}}});
      assert.equal((await request('/pushers',{token:current})).pushers.length,1);
    }
    const lostPath = `/devices/${encodeURIComponent(lost.device_id)}`;
    const revoke = (token,body,status) => request(lostPath,{method:'DELETE',token,body,status});
    const prompt = await revoke(current,undefined,401);
    assert.deepEqual(prompt.flows,[{stages:['m.login.password']}]);
    const emptyJson=await fetch(`${base}${api}${lostPath}`,{method:'DELETE',headers:{authorization:`Bearer ${current}`,'content-type':'application/json'},signal:AbortSignal.timeout(10000)});
    assert.equal(emptyJson.status,401);
    assert.deepEqual((await emptyJson.json()).flows,prompt.flows);
    const deletion = {type:'m.login.password',identifier:{type:'m.id.user',user:'charlie'},password:newPassword,session:prompt.session};
    const sessionless=await revoke(current,{auth:{...deletion,session:undefined}},401);
    assert.equal(sessionless.errcode,'M_FORBIDDEN');
    await revoke(lost.access_token,{auth:deletion},401);
    await revoke(current,{auth:{...deletion,password:'wrong'}},401);
    await revoke(current,{auth:deletion},200);
    await request('/sync',{token:lost.access_token,status:401});
    await request(lostPath,{token:current,status:404});
    if (pushFixture) assert.deepEqual(await request('/pushers',{token:current}),{pushers:[]});
    assert.ok(!(await request('/devices',{token:current})).devices.some(device=>device.device_id===lost.device_id));
    await request('/login',{method:'POST',body:{type:'m.login.password',user:'charlie',password:newPassword,device_id:lost.device_id},status:403});
    await request('/sync',{token:current});
    console.log('PASS: device deletion requires bound password UIA, revokes only the selected device, and prevents ID reuse');
    if (experimentalRooms) {
      const users=Array.from({length:9},(_,i)=>`family-fixture-${i}`);
      for (const user of users) seed(user,hashes.alice);
      const invite=users.map(user=>`@${user}:localhost`);
      await request('/createRoom',{method:'POST',token:current,status:400,body:{invite:[...invite,'@alice:localhost']}});
      const {room_id:familyRoom}=await request('/createRoom',{method:'POST',token:current,body:{name:'Ten-person family fixture',invite}});
      const batch={}, claims={}, sessions=[];
      for (const user of users) {
        const id=`@${user}:localhost`;
        batch[id]={}; claims[id]={};
        for (let i=0;i<2;i++) {
          const {device_id:device,access_token:token}=await login(user,passwords.alice);
          if (i===0) await request(`/join/${encodeURIComponent(familyRoom)}`,{method:'POST',token,body:{}});
          const keys=publicKeys(id,device);
          await request('/keys/upload',{method:'POST',token,body:{device_keys:keys.deviceKeys,one_time_keys:keys.oneTimeKeys,
            fallback_keys:{'signed_curve25519:family-fallback':keys.fallbackKey()}}});
          byteSizedShare(batch[id],device);
          claims[id][device]='signed_curve25519';
          sessions.push({token,device});
        }
      }
      function byteSizedShare(devices,device) {
        devices[device]={algorithm:'m.olm.v1.curve25519-aes-sha2',ciphertext:{fixture:{type:0,body:'x'.repeat(1800)}}};
      }
      const roomMembers=await request(`/rooms/${encodeURIComponent(familyRoom)}/joined_members`,{token:current});
      assert.equal(Object.keys(roomMembers.joined).length,10);
      const keys=await request('/keys/claim',{method:'POST',token:current,body:{one_time_keys:claims}});
      assert.equal(Object.values(keys.one_time_keys).flatMap(Object.keys).length,18);
      await request('/sendToDevice/m.room.encrypted/family-fanout',{method:'PUT',token:current,body:{messages:batch}});
      for (const {token,device} of sessions) {
        const sync=await request('/sync',{token});
        const receipt=sync.to_device.events.find(event=>event.type==='m.room.encrypted');
        assert.equal(receipt?.content.ciphertext.fixture.body.length,1800,`Missing batch delivery for ${device}`);
      }
      console.log('PASS: ten members join a private room and all eighteen recipient devices receive one key-share batch');
      const familyPath=`/rooms/${encodeURIComponent(familyRoom)}`;
      const inviteMember=(user_id,status=200)=>request(`${familyPath}/invite`,{method:'POST',token:current,body:{user_id},status});
      const overCapacity=await inviteMember('@alice:localhost',400);
      assert.equal(overCapacity.errcode,'M_LIMIT_EXCEEDED');
      await request(`${familyPath}/leave`,{method:'POST',token:sessions[0].token,body:{}});
      assert.equal((await inviteMember('@alice:localhost',400)).errcode,'M_LIMIT_EXCEEDED');
      await inviteMember(invite[0]);
      await request(`/join/${encodeURIComponent(familyRoom)}`,{method:'POST',token:sessions[0].token,body:{}});
      assert.equal(Object.keys((await request(`${familyPath}/joined_members`,{token:current})).joined).length,10);
      console.log('PASS: a full room rejects new member records explicitly and can re-invite a prior member');

      const {room_id:secondRoom}=await request('/createRoom',{method:'POST',token:current,body:{invite:[invite[0]]}});
      await request(`/join/${encodeURIComponent(secondRoom)}`,{method:'POST',token:sessions[0].token,body:{}});
      const classic = since=>request(`/sync${since?`?since=${encodeURIComponent(since)}`:''}`,{token:current});
      const slideBody={conn_id:'family-peers',extensions:{e2ee:{enabled:true}}};
      const familySlide = pos=>request(`/org.matrix.simplified_msc3575/sync${pos?`?pos=${encodeURIComponent(pos)}`:''}`,{
        prefix:'/_matrix/client/unstable',method:'POST',token:current,body:slideBody,
      });
      const [classicPeers,slidingPeers]=await Promise.all([classic(),familySlide()]);
      assert.ok(classicPeers.device_lists.changed.includes(invite[0]));
      assert.ok(slidingPeers.extensions.e2ee.device_lists.changed.includes(invite[0]));
      await request(`${familyPath}/leave`,{method:'POST',token:sessions[0].token,body:{}});
      const [oneClassic,oneSliding]=await Promise.all([classic(classicPeers.next_batch),familySlide(slidingPeers.pos)]);
      assert.deepEqual(oneClassic.device_lists.left,[]);
      assert.ok(!oneSliding.extensions.e2ee.device_lists?.left?.length);
      // Simulate the operator removing this account from the roster while
      // its membership in the second room remains unchanged.
      aws('delete-item','--table-name',table,'--key',JSON.stringify({pk:{S:'roster'},sk:{S:users[0]}}));
      const [suspendedClassic,suspendedSliding]=await Promise.all([classic(oneClassic.next_batch),familySlide(oneSliding.pos)]);
      assert.deepEqual(suspendedClassic.device_lists.left,[invite[0]]);
      assert.deepEqual(suspendedSliding.extensions.e2ee.device_lists.left,[invite[0]]);
      assert.deepEqual((await classic(suspendedClassic.next_batch)).device_lists.left,[]);
      assert.ok(!(await familySlide(suspendedSliding.pos)).extensions.e2ee.device_lists?.left?.length);
      await request('/sync',{token:sessions[0].token,status:401});
      const mixedKeys=await request('/keys/query',{method:'POST',token:current,body:{device_keys:{[invite[0]]:[sessions[0].device],[invite[1]]:[]}}});
      assert.deepEqual(Object.keys(mixedKeys.device_keys),[invite[1]]);
      for (const kind of ['master_keys','self_signing_keys','user_signing_keys']) assert.ok(!Object.hasOwn(mixedKeys[kind],invite[0]));
      await request('/keys/query',{method:'POST',token:sessions[0].token,body:{device_keys:{[invite[1]]:[]}},status:401});
      const mixedClaims={one_time_keys:{[invite[0]]:claims[invite[0]],[invite[1]]:claims[invite[1]]}};
      const remainingKeys=await request('/keys/claim',{method:'POST',token:current,body:mixedClaims});
      assert.deepEqual(Object.keys(remainingKeys.one_time_keys),[invite[1]]);
      assert.equal(Object.keys(remainingKeys.one_time_keys[invite[1]]).length,2);
      for (const keys of Object.values(remainingKeys.one_time_keys[invite[1]])) assert.equal(keys['signed_curve25519:family-fallback'].fallback,true);
      await request('/keys/claim',{method:'POST',token:sessions[0].token,body:mixedClaims,status:401});
      console.log('PASS: both sync modes retain a peer across shared rooms and drop it on roster suspension');
    }
    const selections=await Promise.all([login('charlie',newPassword),login('charlie',newPassword)]);
    const ids=selections.map(device=>device.device_id);
    const bulk=(devices,auth,status)=>request('/delete_devices',{method:'POST',token:current,body:{devices,auth},status});
    await bulk([],undefined,400);
    const bulkPrompt=await bulk([...ids,aliceDevice],undefined,401);
    const bulkAuth={type:'m.login.password',identifier:{type:'m.id.user',user:'charlie'},password:newPassword,session:bulkPrompt.session};
    await bulk([ids[0],aliceDevice],bulkAuth,401);
    for (const selected of selections) await request('/account/whoami',{token:selected.access_token});
    await bulk([aliceDevice,...ids.toReversed(),ids[0]],bulkAuth,200);
    for (const selected of selections) await request('/sync',{token:selected.access_token,status:401});
    await request('/account/whoami',{token:alice});
    await request('/account/whoami',{token:current});
    await bulk([...ids,aliceDevice],bulkAuth,200);
    console.log('PASS: bulk revocation binds the exact device set, preserves other accounts, and is retry-safe');
    const remaining = (await login('charlie',newPassword)).access_token;
    await request('/logout/all',{token:current,method:'POST'});
    await request('/account/whoami',{token:remaining,status:401});
    await request('/account/whoami',{token:current,status:401});
    await login('charlie',newPassword);
    console.log('PASS: managed profile, joined-room discovery and single/all session logout');
    console.log('PASS: client password change, session-bound UIA and other-session revocation');
    console.log('PASS: roster login, private room isolation, account removal, reactivation and reset invalidation');
    if (experimentalRooms) {
      // Request captured from the stock Element X Android 26.11.1 Start chat UI.
      const body={initial_state:[
        {type:'m.room.encryption',content:{algorithm:'m.megolm.v1.aes-sha2'},state_key:''},
        {type:'m.room.history_visibility',content:{history_visibility:'invited'},state_key:''},
      ],invite:['@bob:localhost'],is_direct:true,power_level_content_override:{events:{'org.matrix.msc3401.call.member':0},invite:50},preset:'trusted_private_chat'};
      const create=(body,status=200)=>request('/createRoom',{method:'POST',token:alice,body,status});
      await create({...body,invite:['@alice:localhost']},400);
      await create({...body,is_direct:false},400);
      await create({...body,power_level_content_override:{...body.power_level_content_override,users:{'@bob:localhost':101}}},400);
      const {room_id:dm}=await create(body);
      const path=`/rooms/${encodeURIComponent(dm)}`;
      assert.ok((await request('/sync',{token:bob})).rooms.invite[dm]);
      await request(`${path}/messages?dir=b`,{token:bob,status:403});
      await request(`/join/${encodeURIComponent(dm)}`,{method:'POST',token:bob,body:{}});
      assert.deepEqual(await request(`${path}/state/m.room.history_visibility`,{token:bob}),{history_visibility:'invited'});
      assert.equal((await request(`${path}/state/m.room.create`,{token:bob}))['m.federate'],false);
      assert.deepEqual((await request(`${path}/state/m.room.power_levels`,{token:bob})).events,body.power_level_content_override.events);
      await request(`${path}/invite`,{method:'POST',token:alice,body:{user_id:'@charlie:localhost'},status:403});
      await request(`${path}/leave`,{method:'POST',token:bob,body:{}});
      await request(`${path}/invite`,{method:'POST',token:alice,body:{user_id:'@bob:localhost'},status:403});
      await request(`${path}/messages?dir=b`,{token:bob,status:403});
      console.log('PASS: captured Element X DM creation preserves invited history and rejects later admissions');
    }
    if (experimentalRooms && process.argv.includes('--revision-continuity')) {
      const dir=mkdtempSync(resolve('artifacts/local-revision-continuity-'));
      const verify=(phase,leg)=>execFileSync(process.execPath,['scripts/dm-revision-continuity.mjs',phase,base,dir,'--managed-local',leg],{
        encoding:'utf8',timeout:30000,stdio:['ignore','pipe','pipe'],
      });
      try {
        for (const user of ['alice','bob']) {
          mkdirSync(`${dir}/${user}`,{mode:0o700});
          writeFileSync(`${dir}/${user}/password`,passwords[user],{mode:0o600});
        }
        for (const leg of ['rollback-checkpoint','forward-checkpoint']) {
          verify('before',leg);
          await stop();
          await start();
          assert.match(verify('after',leg),/classic and Sliding Sync cursors.*without replay/);
        }
        console.log('PASS: revision continuity tool resumes both sync modes across two local runtime restarts');
      } finally { rmSync(dir,{recursive:true,force:true}); }
    }
  }
  if (commander) {
    let targetRoom = room;
    let clients = ['alice','bob'];
    if (encryptedCommander) {
      await stop();
      encrypted = true;
      table = 'matrix-encrypted-test';
      disableFixture = experimentalRooms;
      createTable();
      for (const user of ['alice','bob']) seed(user,hashes[user]);
      await start();
      targetRoom = '!dm-encrypted-fixture:localhost';
      if (experimentalRooms) {
        clients = ['charlie','delta'];
        for (const [newUser,oldUser] of [['charlie','alice'],['delta','bob']]) {
          seed(newUser,hashes[oldUser]);
          passwords[newUser] = passwords[oldUser];
        }
        const owner = (await login(clients[0],passwords[clients[0]])).access_token;
        const invited = (await login(clients[1],passwords[clients[1]])).access_token;
        targetRoom = (await request('/createRoom',{method:'POST',token:owner,body:{name:'Encrypted group',invite:[`@${clients[1]}:localhost`]}})).room_id;
        await request(`/join/${encodeURIComponent(targetRoom)}`,{method:'POST',token:invited,body:{}});
        const unrelated = (await login('alice',passwords.alice)).access_token;
        assert.deepEqual((await request('/joined_rooms',{token:unrelated})).joined_rooms,[]);
        assert.deepEqual((await request('/keys/query',{method:'POST',token:unrelated,body:{device_keys:{'@charlie:localhost':[]}}})).device_keys,{});
      }
    }
    mkdirSync('artifacts', { recursive: true });
    profiles = mkdtempSync(resolve('artifacts/dm-commander-'));
    const executable = 'scripts/client-deps/matrix-commander-rs-0.13.0/matrix-commander-rs';
    const run = (user, ...args) => {
      try {
        return execFileSync(executable, ['--credentials', `${profiles}/${user}.json`, '--store', `${profiles}/${user}-store`, ...args], {
          encoding: 'utf8', timeout: 35000, stdio: ['ignore', 'pipe', 'pipe'],
        });
      } catch (err) {
        // Don't print execFile's error: it includes the command line and password.
        const detail = String(err.stderr ?? '').replaceAll(passwords[user], '[redacted]').trim();
        throw Error(`matrix-commander-rs failed for ${user}: ${detail || err.code || err.status}`);
      }
    };
    for (const user of clients) {
      // Ephemeral local passwords only: the client accepts passwords as arguments.
      run(user, '--login', 'password', '--homeserver', base, '--user-login', `@${user}:${serverName}`,
        `--password=${passwords[user]}`, '--room-default', targetRoom);
    }
    if (verifyCommander) {
      for (const user of clients) {
        run(user,'--listen','once');
        run(user,'--bootstrap',`--password=${passwords[user]}`);
      }
      const checks = [];
      for (const [signer,target] of [clients,[...clients].reverse()]) {
        const session = JSON.parse(readFileSync(`${profiles}/${signer}.json`,'utf8'));
        const user = `@${signer}:${serverName}`;
        const peer = `@${target}:${serverName}`;
        const query = () => request('/keys/query',{method:'POST',token:session.access_token,body:{device_keys:{[user]:[],[peer]:[]}}});
        const first = await query();
        const signingId = Object.keys(first.user_signing_keys[user].keys)[0];
        assert.equal(first.master_keys[peer].signatures?.[user]?.[signingId],undefined);
        run(signer,'--verify','manual-user','--user',peer);
        const second = await query();
        assert.equal(typeof second.master_keys[peer].signatures[user][signingId],'string');
        checks.push({session,user,peer,signingId});
      }
      for (const {user,peer,signingId} of checks) {
        const requester = checks.find(check=>check.user===peer).session;
        const result = await request('/keys/query',{method:'POST',token:requester.access_token,body:{device_keys:{[peer]:[]}}});
        assert.equal(result.master_keys[peer].signatures?.[user]?.[signingId],undefined);
      }
      console.log('PASS: upstream Matrix client bootstrapped cross-signing and recorded mutual manual user verification');
    }
    if (encryptedCommander) console.log('BEGIN upstream encrypted client exchange');
    if (encryptedCommander) run(clients[1], '--listen', 'once'); // Drive key replenishment before Alice claims a key.
    for (const [sender, receiver] of encryptedCommander ? [clients,[...clients].reverse()] : [clients]) {
      const plaintext = `hello from matrix-commander-rs ${sender}`;
      run(sender, '--message', plaintext);
      if (encryptedCommander) run(receiver, '--listen', 'once'); // Ingest the to-device key before reading history.
      assert.ok(run(receiver, '--listen', 'tail', '--tail', '10').includes(plaintext), `${receiver} could not read ${sender}'s message`);
    }
    if (encryptedCommander) {
      const freshBob = await login(clients[1],passwords[clients[1]]);
      const timeline = (await request('/sync',{token:freshBob.access_token})).rooms.join[targetRoom].timeline.events;
      const messages = timeline.filter(event=>event.type!=='m.room.member');
      assert.equal(messages.length, 2);
      assert.ok(messages.every(event => event.type === 'm.room.encrypted'));
      assert.ok(!JSON.stringify(timeline).includes('hello from matrix-commander-rs'));
    }
    console.log(`PASS: unmodified matrix-commander-rs logged in, sent, and read a message${encryptedCommander ? ' with encryption' : ''}`);
    disableFixture = false;
  }
  if (process.argv.includes('--encrypted-room')) {
    await stop();
    encrypted = true;
    await start();
    const encryptedRoom = '!dm-encrypted-fixture:localhost';
    const encryptedPath = `/rooms/${encodeURIComponent(encryptedRoom)}`;
    const snapshot = await request('/sync', {token:bob});
    assert.deepEqual(Object.keys(snapshot.rooms.join),[encryptedRoom]);
    assert.deepEqual(snapshot.rooms.join[encryptedRoom].timeline.events,[]);
    assert.equal((await request(`${encryptedPath}/state/m.room.encryption`, {token:bob})).algorithm,'m.megolm.v1.aes-sha2');
    await request(`${roomPath}/messages?dir=b`, {token:bob,status:403});
    await send(alice,'plaintext-rejected','must not be stored',encryptedPath,400);
    const ciphertext = {algorithm:'m.megolm.v1.aes-sha2',ciphertext:'opaque fixture value, not real Megolm',session_id:'fixture'};
    await request(`${encryptedPath}/send/m.room.encrypted/one`, {method:'PUT',token:alice,body:ciphertext});
    const next = await request(`/sync?since=${encodeURIComponent(snapshot.next_batch)}`, {token:bob});
    assert.deepEqual(next.rooms.join[encryptedRoom].timeline.events.map(e => [e.type,e.content]),[['m.room.encrypted',ciphertext]]);
    console.log('PASS: encrypted fixture exposes separate room state, rejects plaintext and persists opaque ciphertext');
  }
  if (process.argv.includes('--sdk-prejoin')) {
    if (!experimentalRooms) throw Error('Pre-accept encryption test requires --managed-users --experimental-rooms');
    await stop();
    disableFixture = true;
    table = 'matrix-prejoin-test';
    createTable();
    for (const user of ['alice','bob']) seed(user,hashes[user]);
    await start();
    const [alice,bob]=await Promise.all(['alice','bob'].map(user=>login(user,passwords[user])));
    const {verifyPrejoinMessage}=await import('../tests/recovery/prejoin-message.mjs');
    await verifyPrejoinMessage({base,request,alice,bob});
    disableFixture = false;
  }
  for (const qr of [false,true].filter(qr=>process.argv.includes(qr?'--sdk-qr':'--sdk-sas'))) {
    if (!experimentalRooms) throw Error('SDK verification requires --experimental-rooms');
    await stop();
    disableFixture = true;
    table = qr ? 'matrix-qr-test' : 'matrix-sas-test';
    createTable();
    for (const user of ['alice','bob']) seed(user,hashes[user]);
    await start();
    const alice = {...await login('alice',passwords.alice),password:passwords.alice};
    const bob = {...await login('bob',passwords.bob),password:passwords.bob};
    const {room_id:room} = await request('/createRoom',{method:'POST',token:alice.access_token,body:{preset:'trusted_private_chat',invite:[bob.user_id]}});
    await request(`/join/${encodeURIComponent(room)}`,{method:'POST',token:bob.access_token,body:{}});
    const {verifySas} = await import('../tests/recovery/verify-sas.mjs');
    await verifySas({base,room,alice,bob,qr});
    disableFixture = false;
  }
  if (process.argv.includes('--sdk-recovery')) {
    await stop();
    encrypted = true;
    table = 'matrix-recovery-test';
    createTable();
    seed('alice',hashes.alice);
    if (managed) seed('bob',hashes.bob);
    const removeBobFromRoster=()=>aws('delete-item','--table-name',table,'--key',JSON.stringify({pk:{S:'roster'},sk:{S:'bob'}}));
    disableFixture = experimentalRooms;
    await start();
    const starter = await login('alice',passwords.alice);
    const target = experimentalRooms
      ? (await request('/createRoom',{method:'POST',token:starter.access_token,body:{name:'Managed account recovery'}})).room_id
      : '!dm-encrypted-fixture:localhost';
    const {checkRecovery} = await import('../tests/recovery/recover.mjs');
    let attachment;
    if (testMedia) {
      const plain=randomBytes(65536), key=randomBytes(32), iv=Buffer.concat([randomBytes(8),Buffer.alloc(8)]);
      const cipher=createCipheriv('aes-256-ctr',key,iv);
      const ciphertext=Buffer.concat([cipher.update(plain),cipher.final()]);
      const upload=await fetch(base+'/_matrix/media/v3/upload',{method:'POST',headers:{authorization:`Bearer ${starter.access_token}`},body:ciphertext});
      assert.equal(upload.status,200);
      const {content_uri:url}=await upload.json();
      attachment={file:{url,v:'v2',iv:iv.toString('base64').replace(/=+$/,''),key:{kty:'oct',alg:'A256CTR',ext:true,key_ops:['encrypt','decrypt'],k:key.toString('base64url')},hashes:{sha256:createHash('sha256').update(ciphertext).digest('base64').replace(/=+$/,'')}},
        async verify(file,token){
          assert.match(file.url,/^mxc:\/\/localhost\/[A-Za-z0-9_-]+$/);
          const response=await fetch(base+'/_matrix/client/v1/media/download/'+file.url.slice(6),{headers:{authorization:`Bearer ${token}`}});
          assert.equal(response.status,200);
          const bytes=Buffer.from(await response.arrayBuffer());
          assert.deepEqual(createHash('sha256').update(bytes).digest(),Buffer.from(file.hashes.sha256,'base64'));
          const decipher=createDecipheriv('aes-256-ctr',Buffer.from(file.key.k,'base64url'),Buffer.from(file.iv,'base64'));
          assert.deepEqual(Buffer.concat([decipher.update(bytes),decipher.final()]),plain);
          console.log('PASS: recovered encrypted attachment from copied database and retained media store');
        }};
    }
    let preRevocation;
    const copySnapshot=(name,items)=>{
      table=name; createTable();
      for(let i=0;i<items.length;i+=25){
        const batch={[table]:items.slice(i,i+25).map(Item=>({PutRequest:{Item}}))};
        const result=JSON.parse(aws('batch-write-item','--request-items',JSON.stringify(batch)));
        assert.deepEqual(result.UnprocessedItems,{});
      }
    };
    const snapshot=()=>JSON.parse(aws('scan','--table-name',table,'--consistent-read')).Items;
    const restoreServer=async()=>{
      const old = managed ? await login('alice',passwords.alice) : undefined;
      if (old) {
        const bob = await login('bob',passwords.bob);
        await stop();
        preRevocation={items:snapshot(),token:old.access_token,revokedDevice:old.device_id,suspendedToken:bob.access_token};
        removeBobFromRoster();
        await start();
      }
      if (old) {
        const path = `/devices/${encodeURIComponent(old.device_id)}`;
        const revoke = (body,status) => request(path,{method:'DELETE',token:starter.access_token,body,status});
        const prompt = await revoke({},401);
        await revoke({auth:{type:'m.login.password',identifier:{type:'m.id.user',user:'alice'},session:prompt.session,password:passwords.alice}},200);
        await request('/sync',{token:old.access_token,status:401});
        await request('/sync',{token:preRevocation.suspendedToken,status:401});
      }
      const classic = since => request(`/sync${since?`?since=${encodeURIComponent(since)}`:''}`,{token:starter.access_token});
      const slide = pos => request(`/org.matrix.simplified_msc3575/sync${pos?`?pos=${encodeURIComponent(pos)}`:''}`,{
        prefix:'/_matrix/client/unstable',method:'POST',token:starter.access_token,
        body:{conn_id:'restore-continuity',room_subscriptions:{[target]:{timeline_limit:10,required_state:[['m.room.encryption','']]}},extensions:{e2ee:{enabled:true}}},
      });
      const syncBefore = await classic();
      assert.ok(syncBefore.rooms.join[target].timeline.events.some(event=>event.type==='m.room.encrypted'));
      const slideBefore = experimentalRooms ? await slide() : undefined;
      if (slideBefore) assert.ok(slideBefore.rooms[target].timeline.some(event=>event.type==='m.room.encrypted'));
      // This snapshot is taken after revocation. Restoring an older snapshot
      // requires separately reconciling revocations before serving traffic.
      await stop();
      copySnapshot(table+'-restored',snapshot());
      await start();
      const syncAfter = await classic(syncBefore.next_batch);
      assert.equal(syncAfter.rooms.join[target]?.timeline?.events?.length??0,0);
      if (slideBefore) assert.deepEqual((await slide(slideBefore.pos)).rooms,{});
      if (old) {
        assert.equal((await request('/sync',{token:old.access_token,status:401})).errcode,'M_UNKNOWN_TOKEN');
        assert.ok(!(await request('/devices',{token:starter.access_token})).devices.some(device=>device.device_id===old.device_id));
      }
      console.log(`PASS: copied recovery snapshot preserves sync positions${old?' and prior device revocation':''}`);
    };
    await checkRecovery({request,base,attachment,restoreServer,user:starter.user_id,room:target,token:starter.access_token,
      device:starter.device_id,sliding:experimentalRooms,loginReplacement:()=>login('alice',passwords.alice)});
    if (preRevocation) {
      await stop();
      const authoritative=table;
      copySnapshot(table+'-older',preRevocation.items);
      const checkAccess=()=>spawnSync(process.execPath,['scripts/check-matrix-restore-access.mjs',authoritative,table],{
        env:localAws,encoding:'utf8',timeout:30000,
      });
      const staleRoster=checkAccess();
      assert.equal(staleRoster.status,1);
      assert.match(staleRoster.stderr,/0 missing, 1 stale/);
      // Simulate applying the current roster to the offline copy: Bob was
      // suspended after this snapshot, so only Alice remains eligible.
      assert.ok(preRevocation.items.some(row=>row.pk?.S==='roster' && row.sk?.S==='bob'));
      removeBobFromRoster();
      const staleRevocation=checkAccess();
      assert.equal(staleRevocation.status,1);
      assert.match(staleRevocation.stderr,/missing 1 known device revocation/);
      const output=execFileSync('script',['-q','-e','--echo','never','-c',`node scripts/account-password.mjs reset ${table} alice`,'/dev/null'],{
        env:localAws,encoding:'utf8',stdio:['ignore','pipe','pipe'],timeout:30000,
      });
      const reset=output.match(/^Password: ([A-Za-z0-9_-]+)\r?$/m)?.[1];
      assert.ok(reset,'Operator password reset did not produce a fixture password');
      await start();
      for (const token of [starter.access_token,preRevocation.token,preRevocation.suspendedToken]) {
        assert.equal((await request('/sync',{token,status:401})).errcode,'M_UNKNOWN_TOKEN');
      }
      await login('alice',passwords.alice,403);
      await login('bob',passwords.bob,403);
      const fresh=await login('alice',reset);
      // Reapply the known post-snapshot revocation through the normal API
      // on the isolated listener, before a hypothetical public cutover.
      const path=`/devices/${encodeURIComponent(preRevocation.revokedDevice)}`;
      const prompt=await request(path,{method:'DELETE',token:fresh.access_token,body:{},status:401});
      await request(path,{method:'DELETE',token:fresh.access_token,body:{auth:{type:'m.login.password',identifier:{type:'m.id.user',user:'alice'},session:prompt.session,password:reset}}});
      await request(path,{token:fresh.access_token,status:404});
      await request('/login',{method:'POST',body:{type:'m.login.password',user:'alice',password:reset,device_id:preRevocation.revokedDevice},status:403});
      const joined=(await request('/sync',{token:fresh.access_token})).rooms.join[target];
      assert.ok(joined.timeline.events.some(event=>event.type==='m.room.encrypted'));
      const reconciled=checkAccess();
      assert.equal(reconciled.status,0,reconciled.stderr);
      assert.match(reconciled.stdout,/1 active accounts.*1 known device revocations/);
      console.log('PASS: older copy keeps a suspended account out, rejects historical credentials, and reapplies device revocation before cutover');
      console.log('PASS: read-only access guard rejects a stale roster and missing revocation, then accepts the reconciled local copy');
    }
    disableFixture = false;
  }
  }
  if (process.argv.includes('--element')) {
    if (!interactive) throw Error('--element requires --interactive');
    await stop();
    encrypted = true;
    table = 'matrix-element-test';
    advertiseSliding = process.argv.includes('--advertise-sliding');
    if (advertiseSliding && !experimentalRooms) throw Error('--advertise-sliding requires --experimental-rooms');
    disableFixture = experimentalRooms;
    createTable();
    for (const user of ['alice','bob']) seed(user,hashes[user]);
    await start();
  }
  if (interactive) {
    mkdirSync('artifacts', { recursive: true });
    profiles = mkdtempSync(resolve('artifacts/dm-iamb-'));
    for (const user of ['alice', 'bob']) {
      const path = `${profiles}/${user}`;
      mkdirSync(`${path}/iamb`, { recursive: true, mode: 0o700 });
      writeFileSync(`${path}/password`, passwords[user], { mode: 0o600 });
      writeFileSync(`${path}/iamb/config.toml`, `[profiles.default]\nuser_id = "@${user}:${serverName}"\nurl = "${base}"\npassword_file = ${JSON.stringify(`${path}/password`)}\n`, { mode: 0o600 });
      console.log(`XDG_CACHE_HOME=${path}/cache XDG_DATA_HOME=${path}/data scripts/client-deps/iamb-0.13.1/iamb -C ${path}`);
    }
    console.log('Disposable fixture running; Ctrl-C cleans it up. Test data only.');
    if (process.argv.includes('--element') && experimentalRooms) {
      // This control file exists only in the private disposable profile directory.
      const control = `${profiles}/restart-request`;
      const acknowledgement = `${profiles}/restart-complete`;
      let interrupted = false;
      const interrupt = () => { interrupted = true; };
      process.once('SIGINT',interrupt);
      try {
        writeFileSync(acknowledgement,'ready',{mode:0o600});
        while (!interrupted) {
          if (existsSync(control)) {
            const id = readFileSync(control,'utf8').trim();
            rmSync(control);
            if (!/^[0-9a-f-]{36}$/.test(id)) throw Error('Invalid local restart request');
            await stop();
            await start();
            writeFileSync(acknowledgement,id,{mode:0o600});
          }
          await sleep(150);
        }
      } finally { process.off('SIGINT',interrupt); }
    } else {
      await new Promise(resolve => process.once('SIGINT', resolve));
    }
  }
} finally {
  await stop();
  if (profiles) rmSync(profiles, { recursive: true, force: true });
  if (testMedia) { try {execFileSync('docker',['rm','-f',mediaContainer],{stdio:'ignore'});} catch {} }
  try { execFileSync('docker', ['rm', '-f', container], { stdio: 'ignore' }); } catch {}
}
// The SDK can leave a background timer after stopClient. This is a one-shot
// check; exit only after assertions and fixture cleanup have completed.
if (process.argv.some(arg=>['--sdk-recovery','--sdk-sas','--sdk-qr','--sdk-prejoin'].includes(arg))) process.exit(process.exitCode ?? 0);
