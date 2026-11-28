import assert from 'node:assert/strict';
import {test} from 'node:test';
import {consumer as realConsumer} from './consume.mjs';

const consumer = options => realConsumer({recheck:async()=>true,...options});

const delivery={user:'bob',pusher_id:'fixture-id',pusher:{},event:{event_id:'$x'}};
const batch={Records:[{messageId:'message-1',body:'{"event_id":"$x"}'}]};
function fixture(outcomes) {
  let state='pending';
  let requests=0;
  let removed=false;
  const store={
    async claim() {return {state:state==='pending'?(state='claimed'):state==='claimed'?'busy':state};},
    async retry() {state='pending';},
    async complete() {state='completed';},
    async reject() {removed=true;state='completed';},
  };
  const handle=consumer({store,resolve:async()=>[delivery],send:async()=>outcomes[requests++]});
  return {handle,snapshot:()=>({requests,state,removed})};
}

test('retryable delivery fails only that SQS item and later succeeds',async()=>{
  const {handle,snapshot}=fixture(['retry','accepted']);
  assert.deepEqual(await handle(batch),{batchItemFailures:[{itemIdentifier:'message-1'}]});
  assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.deepEqual(snapshot(),{requests:2,state:'completed',removed:false});
});

test('a gateway-rejected token is handled once without retrying delivery',async()=>{
  const {handle,snapshot}=fixture(['rejected']);
  assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.deepEqual(snapshot(),{requests:1,state:'completed',removed:true});
});

test('a delivery that becomes ineligible is recorded without contacting the gateway',async()=>{
  let completed=false;
  const handle=consumer({
    store:{claim:async()=>({state:'claimed'}),complete:async(_claim,result)=>{assert.equal(result,'suppressed');completed=true;}},
    resolve:async()=>[delivery],recheck:async()=>false,send:async()=>assert.fail('No gateway request permitted'),
  });
  assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.equal(completed,true);
});

test('a failed eligibility read is retryable, not treated as permission to send',async()=>{
  let retried=false;
  const handle=consumer({
    store:{claim:async()=>({state:'claimed'}),retry:async()=>{retried=true;}},
    resolve:async()=>[delivery],recheck:async()=>{throw Error('read unavailable');},send:async()=>assert.fail('No gateway request permitted'),
  });
  assert.deepEqual(await handle(batch),{batchItemFailures:[{itemIdentifier:'message-1'}]});
  assert.equal(retried,true);
});

test('a permanent gateway failure is recorded and reported without identifiers or replay',async()=>{
  let outcome, reports=0, sends=0;
  const handle=consumer({
    store:{claim:async()=>({state:outcome?'completed':'claimed'}),complete:async(_claim,result)=>{outcome=result;}},
    resolve:async()=>[delivery],
    send:async()=>{sends++;return 'failed';},
    onPermanentFailure:(...args)=>{assert.deepEqual(args,[]);assert.equal(outcome,'failed');reports++;},
  });
  for(let i=0;i<2;i++) assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.equal(sends,1);
  assert.equal(reports,1);
});

test('a retrying first device does not starve or replay its healthy sibling',async()=>{
  const completed=new Set(), sent=[];
  const store={claim:async(_event,_user,id)=>({id,state:completed.has(id)?'completed':'claimed'}),
    complete:async({id})=>completed.add(id),retry:async()=>{}};
  const handle=consumer({store,resolve:async()=>['a','b'].map(id=>({...delivery,pusher_id:id,pusher:{id}})),
    send:async(_event,{id})=>{sent.push(id);return id==='a'?'retry':'accepted';}});
  for(let i=0;i<2;i++) assert.deepEqual(await handle(batch),{batchItemFailures:[{itemIdentifier:'message-1'}]});
  assert.deepEqual(sent,['a','b','a']);
});

test('family-sized push fan-out starts concurrent sends but never exceeds twelve',async()=>{
  const ids=Array.from({length:128},(_,i)=>`device-${i}`);
  const completed=new Set();
  let inFlight=0, peak=0;
  const handle=consumer({
    store:{claim:async(_event,_user,id)=>({id,state:'claimed'}),complete:async({id})=>completed.add(id)},
    resolve:async()=>ids.map(id=>({...delivery,pusher_id:id})),
    send:async()=>{
      peak=Math.max(peak,++inFlight);
      await new Promise(resolve=>setImmediate(resolve));
      inFlight--;
      return 'accepted';
    },
  });
  assert.deepEqual(await handle(batch),{batchItemFailures:[]});
  assert.equal(peak,12);
  assert.deepEqual(completed,new Set(ids));
});

test('invalid messages do not stop processing later queue items',async()=>{
  const {handle,snapshot}=fixture(['accepted']);
  assert.deepEqual(await handle({Records:[{messageId:'bad',body:'{'},...batch.Records]}),{batchItemFailures:[{itemIdentifier:'bad'}]});
  assert.equal(snapshot().requests,1);
});
