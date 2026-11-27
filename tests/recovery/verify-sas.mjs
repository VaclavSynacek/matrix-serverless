// Two upstream Matrix JS SDK clients drive the real Rust-crypto SAS handshake.
import assert from 'node:assert/strict';
import {setTimeout as sleep} from 'node:timers/promises';
import {createClient,SyncState} from 'matrix-js-sdk';
import {CryptoEvent,VerificationPhase} from 'matrix-js-sdk/lib/crypto-api/index.js';

async function until(label,read) {
  const deadline = Date.now()+15000;
  do {
    const value = await read();
    if (value) return value;
    await sleep(100);
  } while (Date.now()<deadline);
  throw Error(`Timed out waiting for ${label}`);
}

export async function verifySas({base,room,alice,bob}) {
  const clients = [];
  const errors = [];
  const logger = {trace(){},debug(){},info(){},log(){},warn(){},error(...args){
    if (errors.length<12) errors.push(args.map(arg=>arg instanceof Error ? arg.message : typeof arg==='string' ? arg : '').join(' ').slice(0,300));
  },getChild(){return this;}};
  async function open(account) {
    const client = createClient({baseUrl:base,userId:account.user_id,deviceId:account.device_id,accessToken:account.access_token,
      verificationMethods:['m.sas.v1'],logger});
    clients.push(client);
    await client.initRustCrypto({useIndexedDB:false});
    await client.startClient({lazyLoadMembers:false,initialSyncLimit:10});
    const crypto = client.getCrypto();
    await until('classic sync',()=>[SyncState.Prepared,SyncState.Syncing].includes(client.getSyncState()) && client.getRoom(room));
    await crypto.bootstrapCrossSigning({authUploadDeviceSigningKeys:async makeRequest=>{
      try {return await makeRequest(null);} catch (error) {
        if (error.httpStatus!==401 || !error.data?.session) throw error;
        return makeRequest({type:'m.login.password',session:error.data.session,identifier:{type:'m.id.user',user:account.user_id},password:account.password});
      }
    }});
    return {client,crypto};
  }
  try {
    const [left,right] = await Promise.all([open(alice),open(bob)]);
    await Promise.all([[left,bob.user_id],[right,alice.user_id]].map(([side,peer])=>until('peer cross-signing identity',async()=>(await side.crypto.getUserVerificationStatus(peer)).known)));
    assert.equal((await left.crypto.getUserVerificationStatus(bob.user_id)).isVerified(),false);
    assert.equal((await right.crypto.getUserVerificationStatus(alice.user_id)).isVerified(),false);
    let incoming;
    right.client.on(CryptoEvent.VerificationRequestReceived,request=>{if (request.otherUserId===alice.user_id) incoming=request;});
    async function negotiate() {
      incoming = undefined;
      const outgoing = await left.crypto.requestVerificationDM(bob.user_id,room);
      const accepted = await until('Bob receiving the verification request',()=>incoming);
      await accepted.accept();
      await until('Alice receiving ready',()=>outgoing.phase===VerificationPhase.Ready);
      const sender = await outgoing.startVerification('m.sas.v1');
      const first = sender.verify(); first.catch(()=>{});
      const receiver = await until('Bob receiving the SAS start',()=>accepted.verifier);
      const second = receiver.verify(); second.catch(()=>{});
      const [firstSas,secondSas] = await Promise.all([sender,receiver].map(verifier=>until('SAS emoji',()=>verifier.getShowSasCallbacks())));
      assert.equal(firstSas.sas.emoji?.length,7);
      assert.deepEqual(firstSas.sas.emoji,secondSas.sas.emoji);
      return {outgoing,accepted,firstSas,secondSas,first,second};
    }
    const rejected = await negotiate();
    rejected.firstSas.mismatch();
    await until('both clients cancelling after mismatch',()=>rejected.outgoing.phase===VerificationPhase.Cancelled && rejected.accepted.phase===VerificationPhase.Cancelled);
    await Promise.all([assert.rejects(rejected.first),assert.rejects(rejected.second)]);
    assert.equal((await left.crypto.getUserVerificationStatus(bob.user_id)).isVerified(),false);
    assert.equal((await right.crypto.getUserVerificationStatus(alice.user_id)).isVerified(),false);
    console.log('PASS: declining SAS emoji cancels both clients without trusting either identity');
    const retry = await negotiate();
    await Promise.all([retry.firstSas.confirm(),retry.secondSas.confirm()]);
    await until('both SAS handshakes completing',()=>retry.outgoing.phase===VerificationPhase.Done && retry.accepted.phase===VerificationPhase.Done);
    await Promise.all([retry.first,retry.second]);
    await Promise.all([[left,bob.user_id],[right,alice.user_id]].map(([side,peer])=>until('verified peer identity',async()=>(await side.crypto.getUserVerificationStatus(peer)).isCrossSigningVerified())));
    console.log('PASS: two upstream Matrix SDK clients compared real SAS emoji and verified each other in an encrypted room');
  } catch (error) {
    if (errors.length) console.error('SDK verification diagnostics:',errors);
    throw error;
  } finally {
    for (const client of clients) { client.stopClient(); client.getCrypto()?.stop(); }
  }
}
