import {createHash} from 'node:crypto';
import {Readable} from 'node:stream';
import {writeFile} from 'node:fs/promises';
import assert from 'node:assert/strict';
const base=process.env.G0_BASE_URL || 'https://d3v7nopy54pvz6.cloudfront.net';
const size=Number(process.env.G0_UPLOAD_BYTES || 50*1024*1024);
const chunk=Buffer.alloc(64*1024,0x67);
const hash=createHash('sha256');
const body=Readable.from((async function*(){for(let sent=0;sent<size;sent+=chunk.length){const part=chunk.subarray(0,Math.min(chunk.length,size-sent));hash.update(part);yield part;}})());
const started=Date.now();
const evidence={gate:'G0',size,started:new Date().toISOString(),passed:false};
try {
 const response=await fetch(base+'/probe/s3',{method:'POST',headers:{'content-type':'application/octet-stream','content-length':String(size)},body,duplex:'half',signal:AbortSignal.timeout(120000)});
 evidence.upload_status=response.status;
 assert.equal(response.status,200);
 const upload=await response.json();evidence.upload=upload;
 assert.equal(upload.bytes,size);assert.equal(upload.sha256,hash.digest('hex'));
 assert.ok(upload.parts>=Math.ceil(size/(5*1024*1024)));
 const downloaded=await fetch(base+'/probe/s3?key='+encodeURIComponent(upload.key),{signal:AbortSignal.timeout(120000)});
 evidence.download_status=downloaded.status;assert.equal(downloaded.status,200);
 const downloadedHash=createHash('sha256');let received=0;
 for await(const part of downloaded.body){downloadedHash.update(part);received+=part.length;}
 assert.equal(received,size);assert.equal(downloadedHash.digest('hex'),upload.sha256);
 evidence.received=received;evidence.passed=true;
} catch(error){evidence.error=error.message;process.exitCode=1;}
evidence.elapsed_ms=Date.now()-started;
await writeFile('artifacts/g0-s3-evidence.json',JSON.stringify(evidence,null,2));
console.log(JSON.stringify(evidence,null,2));
