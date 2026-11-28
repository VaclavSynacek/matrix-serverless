import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {test} from 'node:test';
import {elementGateway} from './gateway.mjs';
import {resolvePush,stillEligible} from './resolve.mjs';

const server='example.org';
const room=`!room:${server}`;
const event='$'+'A'.repeat(43);
const roomPk=`private#${room}`;
const seq=20;
const sender=`@alice:${server}`;
const app='im.vector.app.android';
const token='unit-test-only';
const id=createHash('sha256').update(`${app.length}:${app}${token}`).digest('base64url');
function fixture() {
  const rows=new Map();
  const key=(pk,sk)=>JSON.stringify([pk,sk]);
  const set=(pk,sk,value)=>rows.set(key(pk,sk),value);
  const store={get:async(pk,sk)=>rows.get(key(pk,sk)),members:async()=>['alice','bob','charlie'].map(sk=>({sk,membership:'join'}))};
  const data=(pk,value)=>set(pk,'data',{json:JSON.stringify(value)});
  set('push-outbox',event,{room_id:room,seq,expires:100});
  set(roomPk,`id#${event}`,{seq});
  const message={event_id:event,sender,type:'m.room.encrypted',origin_server_ts:2000,content:{ciphertext:'fixture only'}};
  const updateMessage=value=>set(roomPk,`event#${String(seq).padStart(20,'0')}`,{json:JSON.stringify({...message,...value})});
  updateMessage({});
  const pusher={app_id:app,pushkey:token,epoch:'original',device_id:'phone',registered_at:1000,data:{url:elementGateway,format:'event_id_only'}};
  for (const user of ['alice','bob','charlie']) {
    set('roster',user,{activation:'valid'});
    set('credential',user,{activation:'valid',epoch:'original'});
    set(`rooms#${user}`,room,{membership:'join'});
    set(`devices#${user}`,'phone',{sk:'phone'});
    data(`pushers#${user}`,{[id]:pusher});
  }
  set('push-owners',id,{json:JSON.stringify(['alice','bob'])});
  return {store,set,data,updateMessage,pusher,resolve:()=>resolvePush(event,{store,server,now:()=>3000})};
}

test('only active joined owners other than the sender qualify; ciphertext is not returned',async()=>{
  const result=await fixture().resolve();
  assert.deepEqual(result.map(item=>item.user),['bob']);
  assert.deepEqual(result[0].event,{room_id:room,event_id:event});
  assert.equal(JSON.stringify(result).includes('ciphertext'),false);
});

test('a read receipt suppresses delivery only in the matching thread or unthreaded scope',async()=>{
  const sample=fixture();
  const thread='$'+'B'.repeat(43);
  sample.set(roomPk,`id#${event}`,{seq,thread_root:thread});
  sample.data(`receipts#${room}`,{bob:{'m.read#main':{seq},'m.read.private':{seq:seq-1}}});
  assert.equal((await sample.resolve()).length,1);
  sample.data(`receipts#${room}`,{bob:{[`m.read.private#${thread}`]:{seq}}});
  assert.deepEqual(await sample.resolve(),[]);
});

test('fully-read marker suppresses only main timeline pushes at or below its position',async()=>{
  const sample=fixture();
  sample.data(`receipts#${room}`,{bob:{'m.fully_read':{seq:seq-1}}});
  assert.equal((await sample.resolve()).length,1);
  sample.data(`receipts#${room}`,{alice:{'m.fully_read':{seq}},bob:{'m.fully_read':{seq:seq-1}}});
  assert.equal((await sample.resolve()).length,1);
  sample.data(`receipts#${room}`,{bob:{'m.fully_read':{seq}}});
  assert.deepEqual(await sample.resolve(),[]);
  sample.set(roomPk,`id#${event}`,{seq,thread_root:'$'+'B'.repeat(43)});
  assert.equal((await sample.resolve()).length,1);
});

test('ignore lists, redaction, and rejoin after the event suppress pending delivery',async()=>{
  for (const change of [
    f=>f.data('account-data#bob',{global:{'m.ignored_user_list':{content:{ignored_users:{[sender]:{}}}}}}),
    f=>f.updateMessage({unsigned:{redacted_because:{}}}),
    f=>f.set('rooms#bob',room,{membership:'leave'}),
    f=>f.set('rooms#bob',room,{membership:'join',event_ts:2001}),
  ]) {
    const sample=fixture(); change(sample); assert.deepEqual(await sample.resolve(),[]);
  }
});

test('an enabled mute suppresses only its own room and account',async()=>{
  const sample=fixture();
  const setRule=(rule_id,enabled,actions)=>sample.data('account-data#bob',{
    global:{'m.push_rules':{content:{global:{room:[{rule_id,enabled,actions}]}}}},
  });
  setRule(room,true,['dont_notify']);
  assert.deepEqual(await sample.resolve(),[]);
  setRule(room,true,[]);
  assert.deepEqual(await sample.resolve(),[]);
  setRule(room,false,['dont_notify']);
  assert.equal((await sample.resolve()).length,1);
  setRule(`!other:${server}`,true,['dont_notify']);
  assert.equal((await sample.resolve()).length,1);
  setRule(room,true,['notify']);
  assert.equal((await sample.resolve()).length,1);
});

test('exact-room mute overrides affect only their matching room',async()=>{
  const sample=fixture();
  const setOverride=(rule_id,enabled=true,pattern=rule_id)=>sample.data('account-data#bob',{
    global:{'m.push_rules':{content:{global:{override:[{
      rule_id,enabled,default:false,actions:['dont_notify'],conditions:[{kind:'event_match',key:'room_id',pattern}],
    }]}}}},
  });
  setOverride(room);
  assert.deepEqual(await sample.resolve(),[]);
  setOverride(room,false);
  assert.equal((await sample.resolve()).length,1);
  setOverride(`!other:${server}`);
  assert.equal((await sample.resolve()).length,1);
  setOverride(room,true,'*');
  assert.deepEqual(await sample.resolve(),[]); // unknown custom override fails closed
});

test('delivery recheck catches changes made after planning',async()=>{
  for (const change of [
    f=>f.set('devices#bob','phone',{revoked_at:2001}),
    f=>f.set('credential','bob',{activation:'valid',epoch:'new'}),
    f=>f.set('push-owners',id,{json:'[]'}),
    f=>f.data('pushers#bob',{}),
    f=>f.set('rooms#bob',room,{membership:'leave'}),
    f=>f.set('rooms#bob',room,{membership:'join',event_ts:2001}),
    f=>f.data(`receipts#${room}`,{bob:{'m.fully_read':{seq}}}),
    f=>f.data('account-data#bob',{global:{'m.push_rules':{content:{global:{room:[{rule_id:room,enabled:true,actions:[]}]}}}}}),
    f=>f.updateMessage({unsigned:{redacted_because:{}}}),
  ]) {
    const sample=fixture();
    const [delivery]=await sample.resolve();
    const deps={store:sample.store,now:()=>3000};
    assert.equal(await stillEligible(delivery,deps),true);
    assert.equal(await stillEligible(delivery,{...deps,now:()=>100000}),false);
    change(sample);
    assert.equal(await stillEligible(delivery,deps),false);
  }
});

test('stale credentials, newly enrolled pushers and missing ownership are not used',async()=>{
  for (const change of [
    f=>f.set('devices#bob','phone',{revoked_at:2001}),
    f=>f.data('pushers#bob',{[id]:{...f.pusher,device_id:undefined}}),
    f=>f.set('credential','bob',{activation:'valid',epoch:'reissued'}),
    f=>f.set('push-outbox',event,{room_id:room,seq,expires:3}),
    f=>f.data('pushers#bob',{[id]:{...f.pusher,registered_at:2001}}),
    f=>f.set('push-owners',id,{json:'["charlie"]'}),
  ]) {
    const sample=fixture(); change(sample);
    assert.ok(!(await sample.resolve()).some(item=>item.user==='bob'));
  }
});
