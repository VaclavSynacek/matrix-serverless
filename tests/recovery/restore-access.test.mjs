import assert from 'node:assert/strict';
import {test} from 'node:test';
import {checkRestoreAccess,queryPartition} from '../../scripts/check-matrix-restore-access.mjs';

const roster=(...users)=>users.map(user=>({sk:{S:user},activation:{S:'generation'}}));
const device=(id,revoked)=>({sk:{S:id},...(revoked?{revoked_at:{N:'42'}}:{})});
function fixture() {
  const rows={source:{roster:roster('alice'),'devices#alice':[device('lost',true),device('active')]},
    restored:{roster:roster('alice'),'devices#alice':[device('lost',true),device('active')]}};
  const check=()=>checkRestoreAccess({source:'source',restored:'restored',query:(table,pk)=>rows[table][pk]??[]});
  return {rows,check};
}

test('current roster and source tombstones on an isolated table pass',async()=>{
  const {rows,check}=fixture();
  rows.restored.roster[0].activation.S='new-generation';
  rows.restored['devices#alice'].push(device('also-revoked',true));
  assert.deepEqual(await check(),{users:1,revocations:1});
});

test('stale and missing roster entries fail without printing account names',async()=>{
  const {rows,check}=fixture();
  rows.restored.roster=roster('bob');
  await assert.rejects(check(),{message:'Restored roster mismatch: 1 missing, 1 stale'});
});

test('presence of a device without its tombstone fails',async()=>{
  const {rows,check}=fixture();
  rows.restored['devices#alice']=[device('lost')];
  await assert.rejects(check(),{message:'Restored table is missing 1 known device revocation(s)'});
});

test('same-table and empty-source inputs cannot pass',async()=>{
  await assert.rejects(checkRestoreAccess({source:'source',restored:'source',query:()=>assert.fail('no reads')}),/distinct/);
  const {rows,check}=fixture();
  rows.source.roster=[];
  rows.restored.roster=[];
  await assert.rejects(check(),/empty/);
});

test('DynamoDB query projects only safety fields and follows even an empty page',async()=>{
  const cursor={pk:{S:'devices#alice'},sk:{S:'old'}};
  const requests=[];
  const rows=[];
  for await (const item of queryPartition('restored','devices#alice',input=>{
    requests.push(input);
    return requests.length===1?{Items:[],LastEvaluatedKey:cursor}:{Items:[device('lost',true)]};
  })) rows.push(item);
  assert.deepEqual(rows,[device('lost',true)]);
  assert.equal(requests[0].ProjectionExpression,'sk,revoked_at');
  assert.equal(requests[0].ConsistentRead,true);
  assert.deepEqual(requests[1].ExclusiveStartKey,cursor);
});

test('malformed revocation and repeated pagination key fail',async()=>{
  const {rows,check}=fixture();
  rows.source['devices#alice'][0].revoked_at={S:'42'};
  await assert.rejects(check(),/Malformed device revocation/);
  const cursor={pk:{S:'roster'},sk:{S:'alice'}};
  await assert.rejects(async()=>{
    for await (const _ of queryPartition('restored','roster',()=>({Items:[],LastEvaluatedKey:cursor}))) {}
  },/repeated/);
});
