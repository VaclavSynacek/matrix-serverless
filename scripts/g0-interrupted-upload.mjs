import {Readable} from 'node:stream';
import {writeFile} from 'node:fs/promises';
const base=process.env.G0_BASE_URL || 'https://d3v7nopy54pvz6.cloudfront.net';
const controller=new AbortController();
let sent=0;
const stream=Readable.from((async function*(){
 for(let index=0;index<96;index++){sent+=65536;yield Buffer.alloc(65536,0x67);}
 await new Promise(resolve=>setTimeout(resolve,15000));
 yield Buffer.alloc(65536);
})());
const timer=setTimeout(()=>controller.abort(),5000);
let error;
try {await fetch(base+'/probe/s3',{method:'POST',body:stream,duplex:'half',signal:controller.signal});}
catch(cause){error=cause.name;}
clearTimeout(timer);
await writeFile('artifacts/g0-interrupted-upload-client.json',JSON.stringify({gate:'G0',sent_bytes:sent,client_error:error,cleanup_guarantee:'best-effort RAII task; one-day S3 lifecycle fallback on environment loss'},null,2));
console.log({sent,error});
