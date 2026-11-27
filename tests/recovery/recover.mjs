import assert from 'node:assert/strict';
import { createClient, MatrixEvent } from 'matrix-js-sdk';
import { initAsync, OlmMachine, UserId, DeviceId, RoomId, EncryptionSettings, BackupDecryptionKey } from '@matrix-org/matrix-sdk-crypto-wasm';

// Real Megolm and backup encryption from the Matrix Rust crypto SDK. The HTTP
// fixture stores only ciphertext. The recovery device starts with empty memory.
export async function checkRecovery({request,base,user,room,token,device,loginReplacement}) {
  await initAsync();
  const machine = await OlmMachine.initialize(new UserId(user),new DeviceId(device));
  const recovery = BackupDecryptionKey.createRandomKey();
  const publicKey = recovery.megolmV1PublicKey;
  const settings = new EncryptionSettings();
  let replacement;
  try {
    await machine.shareRoomKey(new RoomId(room),[],settings);
    const message = `replacement device recovered ${crypto.randomUUID()}`;
    const encrypted = JSON.parse(await machine.encryptRoomEvent(new RoomId(room),'m.room.message',JSON.stringify({msgtype:'m.text',body:message})));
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
    console.log('PASS: fresh Matrix SDK device restored an encrypted backup and decrypted the old Megolm message');
  } finally {
    replacement?.stopClient();
    // initRustCrypto can run without startClient, so stop its crypto backend explicitly.
    replacement?.getCrypto()?.stop();
    publicKey.free(); recovery.free(); machine.close();
  }
}
