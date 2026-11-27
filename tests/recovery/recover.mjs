import assert from 'node:assert/strict';
import { ClientEvent, createClient, MatrixEvent, SyncState } from 'matrix-js-sdk';
import { initAsync, OlmMachine, UserId, DeviceId, RoomId, EncryptionSettings, BackupDecryptionKey } from '@matrix-org/matrix-sdk-crypto-wasm';

// Real Megolm and backup encryption from the Matrix Rust crypto SDK. The HTTP
// fixture stores only ciphertext. The recovery device starts with empty memory.
export async function checkRecovery({request,base,user,room,token,device,loginReplacement,sliding=false,attachment,restoreServer}) {
  await initAsync();
  const machine = await OlmMachine.initialize(new UserId(user),new DeviceId(device));
  const recovery = BackupDecryptionKey.createRandomKey();
  const publicKey = recovery.megolmV1PublicKey;
  const settings = new EncryptionSettings();
  let replacement;
  try {
    await machine.shareRoomKey(new RoomId(room),[],settings);
    const message = `replacement device recovered ${crypto.randomUUID()}`;
    const encrypted = JSON.parse(await machine.encryptRoomEvent(new RoomId(room),'m.room.message',JSON.stringify(attachment ? {msgtype:'m.file',body:message,file:attachment.file} : {msgtype:'m.text',body:message})));
    const roomPath = `/rooms/${encodeURIComponent(room)}`;
    const sent = await request(`${roomPath}/send/m.room.encrypted/recovery-sdk`,{method:'PUT',token,body:encrypted});
    const version = await request('/room_keys/version',{method:'POST',token,body:{algorithm:publicKey.algorithm,auth_data:{public_key:publicKey.publicKeyBase64}}});
    await machine.enableBackupV1(publicKey.publicKeyBase64,version.version);
    const batch = await machine.backupRoomKeys();
    assert.ok(batch,'SDK must generate a real encrypted backup request');
    try {
      const upload = JSON.parse(batch.body);
      assert.equal(Object.keys(upload.rooms[room].sessions).length,1);
      assert.ok(!JSON.stringify(upload).includes(message));
      assert.ok(!JSON.stringify(upload).includes(recovery.toBase64()));
      const result = await request(`/room_keys/keys?version=${version.version}`,{method:'PUT',token,body:upload});
      assert.equal(result.count,1);
    } finally { batch.free(); }
    if (restoreServer) await restoreServer();
    const login = await loginReplacement();
    assert.notEqual(login.device_id,device);
    replacement = createClient({baseUrl:base,userId:user,deviceId:login.device_id,accessToken:login.access_token,logger:{
      debug(){},info(){},warn(){},error(){},trace(){},log(){},getChild(){return this;},
    }});
    await replacement.initRustCrypto({useIndexedDB:false});
    const cryptoApi = replacement.getCrypto();
    const event = (await request(`${roomPath}/messages?dir=b`,{token:login.access_token})).chunk.find(event=>event.event_id===sent.event_id);
    assert.equal(event.type,'m.room.encrypted');
    assert.ok(!JSON.stringify(event).includes(message));
    await assert.rejects(cryptoApi.decryptEvent(new MatrixEvent(event)));
    const secret = Buffer.from(recovery.toBase64(),'base64');
    try { await cryptoApi.storeSessionBackupPrivateKey(secret,version.version); } finally { secret.fill(0); }
    const restored = await cryptoApi.restoreKeyBackup();
    assert.equal(restored.total,1);
    assert.equal(restored.imported,1);
    const result = await cryptoApi.decryptEvent(new MatrixEvent(event));
    assert.equal(result.clearEvent.content.body,message);
    if (attachment) await attachment.verify(result.clearEvent.content.file,login.access_token);
    console.log('PASS: fresh Matrix SDK device restored an encrypted backup and decrypted the old Megolm message');
    // Exercise the SDK's normal classic-sync startup, not just direct API reads.
    const ready = new Promise((resolve,reject)=>{
      const timer = setTimeout(()=>reject(Error(`Matrix SDK did not prepare sync (${replacement.getSyncState()})`)),12000);
      const handler = state => {
        if (state !== SyncState.Prepared) return;
        clearTimeout(timer);
        replacement.off(ClientEvent.Sync,handler);
        resolve();
      };
      replacement.on(ClientEvent.Sync,handler);
    });
    await Promise.all([replacement.startClient({lazyLoadMembers:false,initialSyncLimit:10}),ready]);
    const historical = replacement.getRoom(room)?.getLiveTimeline().getEvents().find(event=>event.getId()===sent.event_id);
    assert.ok(historical,'SDK sync populated its real room timeline');
    await replacement.decryptEventIfNeeded(historical);
    assert.equal(historical.getContent().body,message);
    console.log('PASS: replacement Matrix SDK client synced and decrypted history in its normal timeline');
    if (sliding) {
      const body = {conn_id:'recovery-check',room_subscriptions:{[room]:{timeline_limit:10,required_state:[['m.room.encryption','']]}},extensions:{e2ee:{enabled:true}}};
      const slide = pos => request(`/org.matrix.simplified_msc3575/sync${pos?`?pos=${encodeURIComponent(pos)}`:''}`,{
        prefix:'/_matrix/client/unstable',method:'POST',token:login.access_token,body,
      });
      const initial = await slide();
      const roomResult = initial.rooms[room];
      assert.equal(roomResult.initial,true);
      assert.ok(roomResult.required_state.some(event=>event.type==='m.room.encryption'));
      const original = roomResult.timeline.find(event=>event.event_id===sent.event_id);
      assert.ok(original,'Sliding Sync must include the backed-up event');
      const decrypt = async event => (await cryptoApi.decryptEvent(new MatrixEvent({...event,room_id:room}))).clearEvent.content.body;
      assert.equal(await decrypt(original),message);
      const nextMessage = `incremental Sliding Sync after recovery ${crypto.randomUUID()}`;
      const nextCiphertext = JSON.parse(await machine.encryptRoomEvent(new RoomId(room),'m.room.message',JSON.stringify({msgtype:'m.text',body:nextMessage})));
      const nextEvent = await request(`${roomPath}/send/m.room.encrypted/recovery-sdk-incremental`,{method:'PUT',token,body:nextCiphertext});
      const delta = await slide(initial.pos);
      assert.equal(delta.rooms[room].num_live,1);
      assert.deepEqual(delta.rooms[room].timeline.map(event=>event.event_id),[nextEvent.event_id]);
      assert.equal(await decrypt(delta.rooms[room].timeline[0]),nextMessage);
      assert.deepEqual((await slide(delta.pos)).rooms,{});
      console.log('PASS: recovered Matrix SDK crypto decrypted real Megolm from initial and incremental Sliding Sync responses');
    }
  } finally {
    replacement?.stopClient();
    // initRustCrypto can run without startClient, so stop its crypto backend explicitly.
    replacement?.getCrypto()?.stop();
    publicKey.free(); recovery.free(); machine.close();
  }
}
