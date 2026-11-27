// Read-only DynamoDB restore verification. The manifest contains keys and hashes,
// not item bodies. Capture while the source is quiescent at the chosen restore point.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readFile,writeFile} from 'node:fs/promises';

const [mode,table,file,probesFile,extra] = process.argv.slice(2);
if (extra || !['capture','verify'].includes(mode) || !/^[A-Za-z0-9_.-]{3,255}$/.test(table??'') || !file
    || (mode==='capture')!==Boolean(probesFile)) {
  throw Error('Usage: node scripts/check-matrix-restore.mjs capture <source-table> <new-manifest> <keys.json> | verify <restored-table> <manifest>');
}
function aws(operation,args) {
  const response = execFileSync('aws',['dynamodb',operation,'--output','json','--no-cli-pager','--cli-input-json',JSON.stringify(args)],{
    encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe'],maxBuffer:1024*1024,
  });
  // The AWS CLI can return no stdout for a missing item, rather than `{}`.
  return response.trim() ? JSON.parse(response) : {};
}
function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (value!==null && typeof value==='object') return `{${Object.keys(value).sort().map(key=>`${JSON.stringify(key)}:${canonical(value[key])}`).join(',')}}`;
  return JSON.stringify(value);
}
function validKey(key) {
  return key && typeof key.pk==='string' && typeof key.sk==='string' && key.pk.length<=512 && key.sk.length>0 && key.sk.length<=512
    && (key.pk==='roster' || key.pk.startsWith('private#') || key.pk.startsWith('room-members#'));
}
const readJson = async path=>JSON.parse(await readFile(path,'utf8'));
const previous = mode==='verify' ? await readJson(file) : null;
if (previous) {
  assert.equal(previous.version,1);
  assert.notEqual(table,previous.source,'Verify a separate restored table, not the source');
}
const probes = previous ? previous.items : await readJson(probesFile);
assert.ok(Array.isArray(probes) && probes.length>0 && probes.length<=64,'Provide between 1 and 64 probes');
assert.ok(probes.every(validKey),'Only roster and private room keys are supported');
assert.equal(new Set(probes.map(({pk,sk})=>JSON.stringify([pk,sk]))).size,probes.length,'Duplicate probe key');
const {Table: description} = aws('describe-table',{TableName:table});
assert.equal(description.TableStatus,'ACTIVE');
assert.deepEqual(description.KeySchema,[{AttributeName:'pk',KeyType:'HASH'},{AttributeName:'sk',KeyType:'RANGE'}]);
const items = probes.map(({pk,sk},index)=>{
  const {Item} = aws('get-item',{TableName:table,ConsistentRead:true,Key:{pk:{S:pk},sk:{S:sk}}});
  assert.ok(Item,`Missing probe ${index+1}`);
  const sha256 = createHash('sha256').update(canonical(Item)).digest('hex');
  if (previous) assert.ok(sha256===previous.items[index].sha256,`Restored probe ${index+1} does not match`);
  return {pk,sk,sha256};
});
if (mode==='capture') {
  await writeFile(file,JSON.stringify({version:1,source:table,captured_at:new Date().toISOString(),items},null,2)+'\n',{flag:'wx',mode:0o600});
  console.log(`Captured ${items.length} DynamoDB probe hashes. No items were changed.`);
} else console.log(`PASS: ${items.length} restored DynamoDB probes match the source manifest`);
