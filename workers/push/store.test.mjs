import assert from 'node:assert/strict';
import {test} from 'node:test';
import {dynamoStore} from './store.mjs';
import {dispatcher} from './dispatch.mjs';

const event='$'+'A'.repeat(43);
const conditional=()=>Object.assign(Error('condition'),{name:'ConditionalCheckFailedException'});

test('a DynamoDB lease guards completion and distinguishes busy from completed',async()=>{
  const calls=[];
  let conflict=false;
  let outcome;
  const store=dynamoStore({table:'local',now:()=>1000,leaseId:()=>'lease',request:async(op,params)=>{
    calls.push([op,params]);
    if (op==='UpdateItem' && params.UpdateExpression.includes('SET lease_token') && conflict) throw conditional();
    if (op==='GetItem') return {Item:outcome?{outcome:{S:outcome}}:{}};
    return {};
  }});
  const claim=await store.claim(event,'bob','slot');
  assert.equal(claim.state,'claimed');
  assert.match(calls[0][1].ConditionExpression,/attribute_not_exists\(outcome\)/);
  assert.equal(calls[0][1].ExpressionAttributeValues[':until'].N,'121000');
  conflict=true;
  assert.deepEqual(await store.claim(event,'bob','slot'),{state:'busy'});
  await store.complete(claim,'accepted');
  assert.equal(calls.at(-1)[1].ExpressionAttributeValues[':token'].S,'lease');
  outcome='accepted';
  assert.deepEqual(await store.claim(event,'bob','slot'),{state:'completed'});
});

test('reject removes only the matching registration and preserves shared ownership',async()=>{
  const registration={epoch:'epoch',registered_at:1};
  let current=registration;
  const updates=[];
  const store=dynamoStore({table:'local',request:async(op,input)=>{
    if (op==='GetItem') return {Item:{json:{S:JSON.stringify(input.Key.pk.S==='push-owners'?['alice','bob']:{slot:current,other:{}})}}};
    updates.push([op,input]);
    return {};
  }});
  const claim={token:'lease',sk:'delivery'};
  const delivery={user:'bob',pusher_id:'slot',registration};
  await store.reject(claim,delivery);
  const [op,{TransactItems}]=updates.pop();
  assert.equal(op,'TransactWriteItems');
  assert.deepEqual(JSON.parse(TransactItems[1].Update.ExpressionAttributeValues[':after'].S),{other:{}});
  assert.deepEqual(JSON.parse(TransactItems[2].Update.ExpressionAttributeValues[':after'].S),['alice']);
  current={...registration,epoch:'new'};
  await store.reject(claim,delivery);
  assert.equal(updates.pop()[0],'UpdateItem');
});

test('stream dispatcher forwards only candidate keys and returns the first failed shard position',async()=>{
  const queued=[];
  const handle=dispatcher({enqueue:async body=>{if (queued.length===1) throw Error('SQS unavailable'); queued.push(JSON.parse(body));}});
  const record=(pk,SequenceNumber,eventName='INSERT')=>({eventName,dynamodb:{SequenceNumber,Keys:{pk:{S:pk},sk:{S:event}},NewImage:{ciphertext:{S:'do not send'}}}});
  assert.deepEqual(await handle({Records:[record('private#x','1'),record('push-outbox','2'),record('push-outbox','3'),record('push-outbox','4')]}),
    {batchItemFailures:[{itemIdentifier:'3'}]});
  assert.deepEqual(queued,[{event_id:event}]);
});
