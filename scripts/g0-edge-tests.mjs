import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
const base = process.env.G0_BASE_URL || 'https://d3v7nopy54pvz6.cloudfront.net';
const evidence = { gate: 'G0', started: new Date().toISOString(), tests: [] };
async function test(name, operation) {
  try { evidence.tests.push({name, passed:true, evidence:await operation()}); }
  catch(error) { evidence.tests.push({name, passed:false, error:error.message}); }
}
for (const authorization of ['Bearer disposable-g0-test', 'X-Matrix origin="g0.invalid",key="ed25519:test",sig="disposable"']) {
  await test(`authorization ${authorization.split(' ')[0]}`, async () => {
    const target = '/probe/echo/%21room%3Aexample.org?x=%2F%25&x=two';
    const body = '{"g0":"exact JSON bytes"}';
    const response = await fetch(base + target, {method:'PUT', headers:{authorization, 'content-type':'application/json'}, body});
    assert.equal(response.status,200);
    assert.equal(response.headers.get('x-probe-authorization'),authorization);
    assert.equal(response.headers.get('x-probe-method'),'PUT');
    assert.equal(response.headers.get('x-probe-target'),target);
    assert.equal(await response.text(),body);
    return {method:'PUT', target, body_bytes:body.length};
  });
}
await test('native resources', async () => {
  const response = await fetch(base + '/probe/resources');
  assert.equal(response.status,200);
  const text = await response.text();
  return {rss: text.match(/^VmRSS:.*$/m)?.[0],threads:text.match(/^Threads:.*$/m)?.[0]};
});
await test('streaming request and response 50 MiB', async () => {
  const bytes=50*1024*1024;
  const chunk=Buffer.alloc(64*1024,0x67);
  const {Readable}=await import('node:stream');
  const body=Readable.from((async function*(){for(let sent=0;sent<bytes;sent+=chunk.length)yield chunk;})());
  const response=await fetch(base+'/probe/echo/stream',{method:'POST',body,duplex:'half',signal:AbortSignal.timeout(120000)});
  assert.equal(response.status,200);
  let received=0;
  for await(const part of response.body){received+=part.length;assert.ok(part.every(byte=>byte===0x67));}
  assert.equal(received,bytes);
  return {sent_bytes:bytes,received_bytes:received,s3_test:false};
});
evidence.finished = new Date().toISOString();
await writeFile('artifacts/g0-edge-evidence.json',JSON.stringify(evidence,null,2));
console.log(JSON.stringify(evidence,null,2));
if(evidence.tests.some(test=>!test.passed))process.exitCode=1;
