// Transport for an already authorized event-id-only Matrix push job.
// The queue consumer must resolve membership, push rules and current pusher ownership first.
import {lookup} from 'node:dns/promises';
import {request} from 'node:https';
import {BlockList,isIPv4} from 'node:net';

export const elementGateway = 'https://matrix.org/_matrix/push/v1/notify';
const nonPublic = new BlockList();
for (const [address,prefix] of [['0.0.0.0',8],['10.0.0.0',8],['100.64.0.0',10],['127.0.0.0',8],['169.254.0.0',16],
  ['172.16.0.0',12],['192.0.0.0',24],['192.0.2.0',24],['192.88.99.0',24],['192.168.0.0',16],['198.18.0.0',15],
  ['198.51.100.0',24],['203.0.113.0',24],['224.0.0.0',4],['240.0.0.0',4]]) nonPublic.addSubnet(address,prefix);

function bounded(value,max) {
  return typeof value==='string' && value.length>0 && value.length<=max && !/[\u0000-\u0020\u007f]/u.test(value);
}
export function payload(job,pusher) {
  if (pusher.kind!=='http' || pusher.data?.url!==elementGateway || pusher.data?.format!=='event_id_only'
    || !bounded(pusher.app_id,64) || !bounded(pusher.pushkey,512)
    || !bounded(job.room_id,255) || !job.room_id.startsWith('!') || !bounded(job.event_id,255) || !job.event_id.startsWith('$')) {
    throw Error('Unsupported push job or registration');
  }
  const {url,...data} = pusher.data;
  if (JSON.stringify(data).length>2048) throw Error('Push gateway data is too large');
  return {notification:{event_id:job.event_id,room_id:job.room_id,prio:'high',
    devices:[{app_id:pusher.app_id,pushkey:pusher.pushkey,data}]}};
}

export async function publicAddress(host,resolve=lookup,timeoutMs=2000) {
  let timer;
  let addresses;
  try {
    addresses = await Promise.race([
      resolve(host,{family:4,all:true}),
      new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('Push gateway DNS lookup timed out')),timeoutMs);}),
    ]);
  } finally { clearTimeout(timer); }
  if (!addresses.length || addresses.some(({address,family})=>family!==4 || !isIPv4(address) || nonPublic.check(address))) {
    throw Error('Push gateway did not resolve exclusively to public IPv4 addresses');
  }
  return addresses[0].address;
}

function post(url,address,body) {
  return new Promise((resolve,reject)=>{
    const req = request(url,{
      method:'POST',agent:false,family:4,signal:AbortSignal.timeout(5000),
      // Keep hostname and TLS certificate verification, but pin the connection
      // to the address already checked above instead of doing another lookup.
      lookup(_host,options,callback) {
        if (options.all) callback(null,[{address,family:4}]);
        else callback(null,address,4);
      },
      headers:{'content-type':'application/json','content-length':Buffer.byteLength(body)},
    },response=>{
      let bytes=0;
      const chunks=[];
      response.on('error',reject);
      response.on('data',chunk=>{
        bytes+=chunk.length;
        if (bytes>16384) response.destroy(Error('Push gateway response exceeded limit'));
        else chunks.push(chunk);
      });
      response.on('end',()=>resolve({status:response.statusCode,body:Buffer.concat(chunks).toString('utf8')}));
    });
    req.on('error',reject);
    req.end(body);
  });
}

export async function notify(job,pusher,{resolve=lookup,send=post}={}) {
  const body = JSON.stringify(payload(job,pusher));
  const url = new URL(elementGateway);
  const address = await publicAddress(url.hostname,resolve);
  const response = await send(url,address,body);
  if (response.status===429 || response.status>=500) return 'retry';
  if (response.status!==200) return 'failed'; // includes redirects; never follow them
  const result = JSON.parse(response.body);
  if (!Array.isArray(result.rejected) || result.rejected.some(key=>typeof key!=='string')) throw Error('Invalid push gateway acknowledgement');
  return result.rejected.includes(pusher.pushkey)?'rejected':'accepted';
}
