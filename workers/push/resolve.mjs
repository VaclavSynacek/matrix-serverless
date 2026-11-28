// Resolve a durable push candidate against current DynamoDB state. The caller
// supplies consistent reads; this module does not send or mutate anything.
import {createHash} from 'node:crypto';
import {isDeepStrictEqual} from 'node:util';
import {elementGateway} from './gateway.mjs';

const localpart=/^[a-z0-9][a-z0-9._=-]{0,63}$/;
const eventId=/^\$[A-Za-z0-9_-]{43}$/;
const eventKey=seq=>`event#${String(seq).padStart(20,'0')}`;
const object=(raw,fallback={})=>raw===undefined ? fallback : JSON.parse(raw);
const slot=(app,key)=>createHash('sha256').update(`${Buffer.byteLength(app)}:${app}${key}`).digest('base64url');
const readMany=(store,pairs)=>store.getMany ? store.getMany(pairs) : Promise.all(pairs.map(([pk,sk])=>store.get(pk,sk)));

function alreadyRead(receipts,user,sequence,thread) {
  const own = receipts[user];
  if (!own) return false;
  const scopes=['m.read','m.read.private',`m.read#${thread}`,`m.read.private#${thread}`];
  // The private fully-read marker describes a position on the main room
  // timeline. It does not indicate that the user opened a separate thread.
  if (thread==='main') scopes.push('m.fully_read');
  return scopes.some(kind=>Number.isSafeInteger(own[kind]?.seq) && own[kind].seq>=sequence);
}

function suppress(account,room,sender) {
  if (Object.hasOwn(account.global?.['m.ignored_user_list']?.content?.ignored_users??{},sender)) return true;
  const rules = account.global?.['m.push_rules']?.content?.global;
  if (rules===undefined) return false;
  if (!rules || typeof rules!=='object' || Array.isArray(rules)) return true;
  // Fail closed if a restored snapshot has custom rules we cannot evaluate.
  if (rules.override!==undefined && !Array.isArray(rules.override)) return true;
  for (const rule of rules.override??[]) {
    if (rule?.default===true) continue;
    const pattern=rule?.rule_id;
    if (rule?.default!==false || typeof pattern!=='string' || !pattern.startsWith('!')
        || !isDeepStrictEqual(rule.conditions,[{kind:'event_match',key:'room_id',pattern}])
        || !(isDeepStrictEqual(rule.actions,[]) || isDeepStrictEqual(rule.actions,['dont_notify']))) return true;
    if (rule.enabled && pattern===room) return true;
  }
  for (const kind of ['content','sender','underride']) {
    if (rules[kind]!==undefined && (!Array.isArray(rules[kind]) || rules[kind].some(rule=>rule?.default!==true))) return true;
  }
  if (rules.room!==undefined && !Array.isArray(rules.room)) return true;
  const rule=(rules.room??[]).find(entry=>entry?.rule_id===room && entry.enabled);
  return rule!==undefined && (rule.actions?.length!==1 || rule.actions[0]!=='notify');
}

export async function resolvePush(event,{store,server,now=Date.now}) {
  if (!eventId.test(event)) throw Error('Invalid push candidate ID');
  const job = await store.get('push-outbox',event);
  // Reject stale candidates even while DynamoDB TTL deletion is pending.
  if (!job || !Number.isSafeInteger(job.expires) || job.expires<=Math.floor(now()/1000)) return [];
  const room = job.room_id;
  const sequence = job.seq;
  if (!Number.isSafeInteger(sequence) || sequence<1 || typeof room!=='string' || !room.startsWith('!') || !room.includes(':')
      || room.length>255 || room.slice(room.indexOf(':')+1)!==server) throw Error('Invalid stored push candidate');
  const eventPartition = `private#${room}`;
  const [stored,receiptRow,memberRows,index] = await Promise.all([
    store.get(eventPartition,eventKey(sequence)),store.get(`receipts#${room}`,'data'),
    store.members(`room-members#${room}`,12),store.get(eventPartition,`id#${event}`),
  ]);
  const message = object(stored?.json);
  if (message.event_id!==event || index?.seq!==sequence || message.type!=='m.room.encrypted'
      || message.unsigned?.redacted_because || message.content?.['m.relates_to']?.rel_type==='m.replace') return [];
  if (!Number.isSafeInteger(message.origin_server_ts) || typeof message.sender!=='string') throw Error('Invalid stored push event');
  const thread = index.thread_root??'main';
  const receipts = object(receiptRow?.json);
  const pending = [];
  for (const row of memberRows) {
    const user = row.sk;
    if (row.membership!=='join' || !localpart.test(user) || message.sender===`@${user}:${server}`
        || (row.event_ts??0)>message.origin_server_ts || alreadyRead(receipts,user,sequence,thread)) continue;
    const [roster,credential,account,pushers,member] = await readMany(store,[
      ['roster',user],['credential',user],[`account-data#${user}`,'data'],
      [`pushers#${user}`,'data'],[`rooms#${user}`,room],
    ]);
    if (!roster?.activation || credential?.activation!==roster.activation || typeof credential?.epoch!=='string'
        || member?.membership!=='join' || (member.event_ts??0)>message.origin_server_ts || suppress(object(account?.json),room,message.sender)) continue;
    for (const [id,pusher] of Object.entries(object(pushers?.json))) {
      if (pusher.epoch!==credential.epoch || !Number.isSafeInteger(pusher.registered_at) || pusher.registered_at<=0
          || pusher.registered_at>message.origin_server_ts || pusher.data?.url!==elementGateway || pusher.data?.format!=='event_id_only'
          || typeof pusher.app_id!=='string' || typeof pusher.pushkey!=='string' || id!==slot(pusher.app_id,pusher.pushkey)) continue;
      // Legacy registrations without a device binding must be renewed.
      if (typeof pusher.device_id!=='string' || !/^[A-Za-z0-9_-]{1,64}$/.test(pusher.device_id)) continue;
      pending.push({user,pusher_id:id,registration:pusher,
        context:{sequence,thread,sender:message.sender,sentAt:message.origin_server_ts,expires:job.expires},
        event:{room_id:room,event_id:event},pusher:{kind:'http',app_id:pusher.app_id,pushkey:pusher.pushkey,data:pusher.data}});
    }
  }
  const authorization = await readMany(store,pending.flatMap(({user,pusher_id,registration})=>[
    [`devices#${user}`,registration.device_id],['push-owners',pusher_id],
  ]));
  return pending.filter(({user},i)=>{
    const device=authorization[2*i];
    if (!device || device.revoked_at!==undefined) return false;
    const ownership=object(authorization[2*i+1]?.json,[]);
    return Array.isArray(ownership) && ownership.includes(user);
  });
}

// Recheck once a worker has a claim and a free delivery lane. This narrows
// the race with changes during fan-out; it cannot recall an in-flight push.
export async function stillEligible({user,pusher_id:id,registration,event,context},{store,now=Date.now}) {
  const room=event.room_id;
  const {sequence,thread,sender,sentAt,expires}=context;
  if (expires<=Math.floor(now()/1000)) return false;
  const [roster,credential,device,owner,pushers,member,account,receipts,stored]=await readMany(store,[
    ['roster',user],['credential',user],[`devices#${user}`,registration.device_id],['push-owners',id],
    [`pushers#${user}`,'data'],[`rooms#${user}`,room],[`account-data#${user}`,'data'],
    [`receipts#${room}`,'data'],[`private#${room}`,eventKey(sequence)],
  ]);
  const owners=object(owner?.json,[]);
  const message=object(stored?.json);
  return Boolean(roster?.activation && credential?.activation===roster.activation && credential?.epoch===registration.epoch
    && device && device.revoked_at===undefined && Array.isArray(owners) && owners.includes(user)
    && isDeepStrictEqual(object(pushers?.json)[id],registration)
    && member?.membership==='join' && (member.event_ts??0)<=sentAt
    && !suppress(object(account?.json),room,sender) && !alreadyRead(object(receipts?.json),user,sequence,thread)
    && message.event_id===event.event_id && !message.unsigned?.redacted_because);
}
