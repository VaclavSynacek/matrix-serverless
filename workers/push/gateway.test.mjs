import assert from 'node:assert/strict';
import {test} from 'node:test';
import {elementGateway,notify,payload,publicAddress} from './gateway.mjs';

const job={room_id:'!room:example.org',event_id:'$event',content:'must not be forwarded',sender:'@sender:example.org'};
const pusher={kind:'http',app_id:'im.vector.app.android',pushkey:'test-token',data:{url:elementGateway,format:'event_id_only'}};
const resolvePublic=async()=>[{address:'8.8.8.8',family:4}];

test('only event IDs and permitted gateway metadata are sent',()=>{
  assert.deepEqual(payload(job,pusher),{notification:{room_id:job.room_id,event_id:job.event_id,prio:'high',devices:[{
    app_id:pusher.app_id,pushkey:pusher.pushkey,data:{format:'event_id_only'},
  }]}});
  assert.throws(()=>payload(job,{...pusher,data:{...pusher.data,url:'https://matrix.org.evil.test/_matrix/push/v1/notify'}}));
});

test('private and non-IPv4 DNS answers prevent the request',async()=>{
  for (const [address,family] of [['127.0.0.1',4],['169.254.169.254',4],['10.1.1.1',4],['::1',6]]) {
    const resolve=async()=>[...await resolvePublic(),{address,family}];
    await assert.rejects(publicAddress('matrix.org',resolve),/public IPv4/);
    await assert.rejects(notify(job,pusher,{resolve,send:async()=>assert.fail('No connection allowed')}),/public IPv4/);
  }
});

test('a stalled DNS lookup cannot hold a delivery lane indefinitely',async()=>{
  await assert.rejects(publicAddress('matrix.org',()=>new Promise(()=>{}),5),/DNS lookup timed out/);
});

test('gateway response classification distinguishes rejection, retry and redirects',async()=>{
  for (const [status,body,expected] of [[200,'{"rejected":[]}','accepted'],[200,'{"rejected":["test-token"]}','rejected'],
    [429,'','retry'],[502,'','retry'],[302,'','failed'],[400,'','failed']]) {
    let calls=0;
    const outcome=await notify(job,pusher,{resolve:resolvePublic,send:async(url,address,bodySent)=>{
      calls++;
      assert.equal(url.href,elementGateway);
      assert.equal(address,'8.8.8.8');
      assert.deepEqual(JSON.parse(bodySent),payload(job,pusher));
      return {status,body};
    }});
    assert.equal(outcome,expected);
    assert.equal(calls,1);
  }
});
