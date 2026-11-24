import { createHash, createHmac } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import assert from 'node:assert/strict';
const output = JSON.parse(await readFile('artifacts/g0-outputs.json'));
const host = output.events_dns.value.HTTP;
const region = process.env.AWS_REGION || process.env.AWS_DEFAULT_REGION || 'eu-central-1';
const base = process.env.G0_BASE_URL || 'https://d3v7nopy54pvz6.cloudfront.net';
const sha = value => createHash('sha256').update(value).digest('hex');
const hmac = (key,value) => createHmac('sha256',key).update(value).digest();
const position = `${Date.now()}-${process.pid}`;
async function publish() {
  const body = JSON.stringify({channel:'/matrix/changes',events:[JSON.stringify({v:1,kind:'sync.changed',position})]});
  const date = new Date().toISOString().replace(/[:-]|\.\d{3}/g,'');
  const headers = {'content-type':'application/json',host,'x-amz-date':date};
  if(process.env.AWS_SESSION_TOKEN) headers['x-amz-security-token']=process.env.AWS_SESSION_TOKEN;
  const names=Object.keys(headers).sort();
  const canonical=['POST','/event','',names.map(name=>`${name}:${headers[name]}\n`).join(''),names.join(';'),sha(body)].join('\n');
  const scope=`${date.slice(0,8)}/${region}/appsync/aws4_request`;
  let key=hmac(`AWS4${process.env.AWS_SECRET_ACCESS_KEY}`,date.slice(0,8));
  for(const value of [region,'appsync','aws4_request'])key=hmac(key,value);
  const signature=hmac(key,`AWS4-HMAC-SHA256\n${date}\n${scope}\n${sha(canonical)}`).toString('hex');
  headers.authorization=`AWS4-HMAC-SHA256 Credential=${process.env.AWS_ACCESS_KEY_ID}/${scope}, SignedHeaders=${names.join(';')}, Signature=${signature}`;
  const response=await fetch(`https://${host}/event`,{method:'POST',headers,body});
  assert.equal(response.status,200,'publish HTTP failed');
  const result=await response.json();
  assert.equal(result.failed?.length ?? 0,0,'individual publish failure');
  return {successful:result.successful?.length ?? null};
}
assert.equal(await (await fetch(base+'/probe/ready')).text(),'ready','subscriber not acknowledged');
const started=Date.now();
const requests=Array.from({length:100},(_,index)=>(async()=>{
  // Stay below endpoint rate cap when opening requests.
  await new Promise(resolve=>setTimeout(resolve,index*15));
  const response=await fetch(base+'/probe/watch',{signal:AbortSignal.timeout(70000)});
  const body=await response.text();
  let data; try {data=JSON.parse(body)} catch {}
  return {status:response.status,data,elapsed_ms:Date.now()-started};
})());
await new Promise(resolve=>setTimeout(resolve,6000));
const publishStarted=Date.now()-started;
const publication=await publish();
const results=await Promise.all(requests);
const environments=[...new Set(results.map(result=>result.data?.environment).filter(Boolean))];
const evidence={position,environments,gate:'G0',time:new Date().toISOString(),publication,results,placement_note:'100 held requests exceeds configured per-environment cap 64; explicit environment identity still requires corroborating metrics'};
await writeFile('artifacts/g0-fanout-evidence.json',JSON.stringify(evidence,null,2));
assert.ok(results.every(result=>result.status===200 && result.data?.woke && result.data?.ready && result.data?.events>0 && result.data?.position===position && result.elapsed_ms>=publishStarted),'not all waiters woke');
assert.ok(environments.length>=2,'fewer than two distinct execution environments');
console.log(`PASS: correlated publish woke 100 waiters across ${environments.length} environments`);
