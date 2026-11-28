// Stock Matrix JS SDK + Rust crypto, against a disposable local homeserver.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {pathToFileURL} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';
import {createClient,SyncState} from 'matrix-js-sdk';

async function until(label,check) {
  const deadline=Date.now()+15000;
  do {
    const value=await check();
    if(value) return value;
    await sleep(100);
  } while(Date.now()<deadline);
  throw Error(`Timed out: ${label}`);
}

export async function verifyPrejoinMessage({base,request,alice,bob}) {
  const clients=[];
  const offeredKeys=new Set();
  let sharedWhileInvited=false;
  const logger={trace(){},debug(){},info(){},log(){},warn(){},error(){},getChild(){return this;}};
  async function open(account) {
    const client=createClient({baseUrl:base,userId:account.user_id,deviceId:account.device_id,accessToken:account.access_token,logger,
      fetchFn:async(url,opts)=>{
        const response=await fetch(url,opts);
        const path=new URL(url).pathname;
        if (response.ok && path.endsWith('/keys/upload') && opts.method==='POST' && Object.keys(JSON.parse(opts.body??'{}').one_time_keys??{}).length) offeredKeys.add(account.user_id);
        if (response.ok && account===alice && path.includes('/sendToDevice/m.room.encrypted/') && JSON.parse(opts.body).messages?.[bob.user_id]?.[bob.device_id]) sharedWhileInvited=true;
        return response;
      }});
    clients.push(client);
    await client.initRustCrypto({useIndexedDB:false});
    await client.startClient({lazyLoadMembers:false,initialSyncLimit:20});
    await until('initial sync and one-time key upload',()=>[SyncState.Prepared,SyncState.Syncing].includes(client.getSyncState()) && offeredKeys.has(account.user_id));
    return client;
  }
  try {
    const [sender,receiver]=await Promise.all([open(alice),open(bob)]);
    const {room_id:room}=await sender.createRoom({preset:'trusted_private_chat',is_direct:true,invite:[bob.user_id],
      power_level_content_override:{events:{'org.matrix.msc3401.call.member':0},invite:50},initial_state:[
        {type:'m.room.encryption',state_key:'',content:{algorithm:'m.megolm.v1.aes-sha2'}},
        {type:'m.room.history_visibility',state_key:'',content:{history_visibility:'invited'}},
      ]});
    await until('sender sees the encrypted DM with Bob invited',()=>{
      const dm=sender.getRoom(room);
      return dm?.getMember(bob.user_id)?.membership==='invite' && dm.currentState.getStateEvents('m.room.encryption','');
    });
    await until('recipient sees invitation',()=>receiver.getRoom(room)?.getMyMembership()==='invite');
    const marker=`pre-accept message ${crypto.randomUUID()}`;
    const {event_id:eventId}=await sender.sendTextMessage(room,marker);
    const sharedBeforeAccept=sharedWhileInvited;
    const path=`/rooms/${encodeURIComponent(room)}`;
    await request(`${path}/event/${encodeURIComponent(eventId)}`,{token:bob.access_token,status:403});
    assert.deepEqual((await request('/keys/query',{method:'POST',token:bob.access_token,
      body:{device_keys:{[alice.user_id]:[alice.device_id]}}})).device_keys,{});
    await request('/sendToDevice/m.key.verification.request/prejoin-forbidden',{method:'PUT',token:alice.access_token,status:403,
      body:{messages:{[bob.user_id]:{[bob.device_id]:{}}}}});
    assert.equal(receiver.getRoom(room).getMyMembership(),'invite');
    const wire=await request(`${path}/event/${encodeURIComponent(eventId)}`,{token:alice.access_token});
    assert.equal(wire.type,'m.room.encrypted');
    assert.ok(!JSON.stringify(wire).includes(marker));
    await receiver.joinRoom(room);
    const event=await until('pre-accept event in the joined room timeline',()=>receiver.getRoom(room)?.getLiveTimeline().getEvents().find(e=>e.getId()===eventId));
    await receiver.decryptEventIfNeeded(event);
    assert.equal(event.getContent().body,marker,'Recipient could not decrypt the original pre-accept message after joining');
    assert.equal(sharedBeforeAccept,true,'Sender did not share the room key with the invited device before sending');
    console.log('PASS: stock SDK recipient decrypted the original pre-accept DM after joining, without a resend');
  } finally {
    for (const client of clients) { client.stopClient(); client.getCrypto()?.stop(); }
  }
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  const base='http://127.0.0.1:31988';
  const [profiles]=process.argv.slice(2);
  assert.ok(profiles,'Provide the private disposable fixture profile directory');
  const request=async(path,{method='GET',token,body,status=200}={})=>{
    const response=await fetch(base+'/_matrix/client/v3'+path,{method,signal:AbortSignal.timeout(10000),
      headers:{...(token?{authorization:`Bearer ${token}`}:{}),...(body?{'content-type':'application/json'}:{})},body:body?JSON.stringify(body):undefined});
    assert.equal(response.status,status,`${method} ${path}`);
    return response.json();
  };
  try {
    const [alice,bob]=await Promise.all(['alice','bob'].map(async user=>request('/login',{method:'POST',
      body:{type:'m.login.password',identifier:{type:'m.id.user',user},password:await readFile(`${profiles}/${user}/password`,'utf8')}})));
    await verifyPrejoinMessage({base,request,alice,bob});
    process.exit(0);
  } catch(error) { console.error(error.message); process.exit(1); }
}
