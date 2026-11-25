// Test-image-only adapter. No registration code is packaged into the Lambda archive.
import { spawn, execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { randomUUID } from 'node:crypto';
import { createServer } from 'node:http';
import { setTimeout as sleep } from 'node:timers/promises';

const exec = promisify(execFile);
const server = process.env.SERVER_NAME ?? 'hs1';
const table = 'complement-test';
const endpoint = 'http://127.0.0.1:38080';
const origin = 'http://127.0.0.1:38081';
const env = {...process.env, AWS_ACCESS_KEY_ID:'local',AWS_SECRET_ACCESS_KEY:'local',AWS_REGION:'us-east-1',AWS_DEFAULT_REGION:'us-east-1',
  AWS_EC2_METADATA_DISABLED:'true',AWS_ENDPOINT_URL:endpoint,AWS_LAMBDA_HTTP_ENDPOINT:'127.0.0.1:38081',MATRIX_DM_SERVER:server,
  MATRIX_DM_TABLE:table,MATRIX_MANAGED_USERS:'true',MATRIX_EXPERIMENTAL_ROOMS:'true'};
const dynamo = (...args) => exec('aws',['--endpoint-url',endpoint,'dynamodb',...args],{env,timeout:5000});
const children = [spawn('java',['-Djava.library.path=/dynamodb/DynamoDBLocal_lib','-jar','/dynamodb/DynamoDBLocal.jar','-port','38080','-inMemory','-sharedDb'],{stdio:'inherit'})];
const stop = () => { for(const child of children) child.kill('SIGTERM'); process.exit(0); };
process.on('SIGTERM',stop); process.on('SIGINT',stop);
for(let attempt=0;;attempt++) {
  try {await dynamo('list-tables');break;} catch(e) {if(attempt===20)throw e;await sleep(300);}
}
await dynamo('create-table','--table-name',table,'--attribute-definitions','AttributeName=pk,AttributeType=S','AttributeName=sk,AttributeType=S',
  '--key-schema','AttributeName=pk,KeyType=HASH','AttributeName=sk,KeyType=RANGE','--billing-mode','PAY_PER_REQUEST');
children.push(spawn(process.execPath,['index.js'],{env,stdio:'inherit'}));
for(let attempt=0;;attempt++) {
  try {if((await fetch(origin+'/health/live')).ok) break;} catch {}
  if(attempt===60) throw Error('native listener not ready');
  await sleep(100);
}
function reply(res,status,body) {res.writeHead(status,{'content-type':'application/json'}).end(JSON.stringify(body));}
async function hash(password) {
  return new Promise((resolve,reject)=>{
    const p=spawn('./dm_password_hash',['--test-only'],{stdio:['pipe','pipe','ignore']});let out='';
    p.stdout.on('data',data=>out+=data);p.on('error',reject);
    p.stdin.on('error',reject);p.on('close',code=>code===0?resolve(out.trim()):reject(Error('fixture hashing failed')));
    p.stdin.end(password);
  });
}
async function body(req) {
  let bytes=0;const chunks=[];
  for await(const chunk of req) {bytes+=chunk.length;if(bytes>16384)throw Error('oversized request');chunks.push(chunk);}
  return Buffer.concat(chunks);
}
createServer(async (req,res)=>{
  try {
    if(req.method==='POST' && /^\/_matrix\/client\/(v3|r0)\/register(?:\?|$)/.test(req.url)) {
      const data=JSON.parse(await body(req));
      if(data.auth?.type!=='m.login.dummy') return reply(res,401,{session:'test-only',params:{},flows:[{stages:['m.login.dummy']}]});
      const localpart=data.username?.toLowerCase();
      if(!/^[a-z0-9][a-z0-9._=-]{0,63}$/.test(localpart??'')||typeof data.password!=='string'||data.password.length>512) return reply(res,400,{errcode:'M_INVALID_PARAM'});
      const activation=randomUUID();
      const row=(pk,attributes)=>({pk:{S:pk},sk:{S:localpart},...Object.fromEntries(Object.entries(attributes).map(([k,v])=>[k,{S:v}]))});
      const put=item=>({Put:{TableName:table,Item:item,ConditionExpression:'attribute_not_exists(pk)'}});
      await dynamo('transact-write-items','--transact-items',JSON.stringify([put(row('roster',{activation,display_name:localpart})),
        put(row('credential',{activation,epoch:randomUUID(),password_hash:await hash(data.password)}))]));
      const login=await fetch(origin+'/_matrix/client/v3/login',{method:'POST',headers:{'content-type':'application/json'},
        body:JSON.stringify({type:'m.login.password',user:localpart,password:data.password,device_id:data.device_id})});
      return reply(res,login.status,await login.json());
    }
    const headers={};
    for(const name of ['authorization','content-type']) if(req.headers[name])headers[name]=req.headers[name];
    const method=req.method;
    const upstream=await fetch(origin+req.url,{method,headers,body:['GET','HEAD'].includes(method)?undefined:await body(req),redirect:'manual'});
    res.writeHead(upstream.status,{'content-type':upstream.headers.get('content-type')??'application/json'}).end(Buffer.from(await upstream.arrayBuffer()));
  } catch {reply(res,500,{errcode:'M_UNKNOWN',error:'Complement fixture request failed'});}
}).listen(8008,'0.0.0.0');
