import assert from 'node:assert/strict';
import {writeFile} from 'node:fs/promises';
const base=process.env.G0_BASE_URL || 'https://d3v7nopy54pvz6.cloudfront.net';
const evidence={gate:'G0',started:new Date().toISOString(),samples:[],passed:false,note:'Six 60-second waits span the 300-second AppSync heartbeat deadline; does not prove 24-hour behavior or credential rotation.'};
try {
 for(let index=0;index<6;index++){
  const started=Date.now();
  const response=await fetch(base+'/probe/watch',{signal:AbortSignal.timeout(70000)});
  const data=await response.json();const elapsed_ms=Date.now()-started;
  evidence.samples.push({status:response.status,elapsed_ms,...data});
  await writeFile('artifacts/g0-idle-timeouts-evidence.json',JSON.stringify(evidence,null,2));
  assert.equal(response.status,200);assert.equal(data.woke,false);assert.equal(data.ready,true);assert.ok(elapsed_ms>=59000&&elapsed_ms<70000);
  console.log(`PASS idle timeout ${index+1}/6 ${elapsed_ms}ms environment=${data.environment}`);
 }
 evidence.passed=true;
} catch(error){evidence.error=error.message;process.exitCode=1;}
evidence.finished=new Date().toISOString();
await writeFile('artifacts/g0-idle-timeouts-evidence.json',JSON.stringify(evidence,null,2));
