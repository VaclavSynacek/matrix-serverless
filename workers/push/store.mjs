import {createHash,randomUUID} from 'node:crypto';
import {isDeepStrictEqual} from 'node:util';
import {setTimeout as delay} from 'node:timers/promises';

const s=S=>({S});
const n=value=>({N:String(value)});
const key=(pk,sk)=>({pk:s(pk),sk:s(sk)});
const conditional=error=>error.name==='ConditionalCheckFailedException';
const unpack=item=>item && Object.fromEntries(Object.entries(item).map(([name,value])=>[name,value.S??(value.N===undefined?value.BOOL:Number(value.N))]));

export function dynamoStore({request,table,now=Date.now,leaseId=randomUUID}) {
  const call=(operation,params)=>request(operation,{TableName:table,...params});
  const get=async(pk,sk)=>unpack((await call('GetItem',{Key:key(pk,sk),ConsistentRead:true})).Item);
  async function getMany(pairs) {
    const id=(pk,sk)=>JSON.stringify([pk,sk]);
    const unique=[...new Map(pairs.map(([pk,sk])=>[id(pk,sk),key(pk,sk)])).values()];
    const found=new Map();
    for (let start=0;start<unique.length;start+=100) {
      let pending=unique.slice(start,start+100);
      for (let attempt=0;pending.length;attempt++) {
        if (attempt===4) throw Error('DynamoDB batch read remained incomplete');
        if (attempt) await delay(20 * 2**(attempt-1));
        const result=await request('BatchGetItem',{RequestItems:{[table]:{Keys:pending,ConsistentRead:true}}});
        for (const item of result.Responses?.[table]??[]) {
          const row=unpack(item);
          found.set(id(row.pk,row.sk),row);
        }
        pending=result.UnprocessedKeys?.[table]?.Keys??[];
      }
    }
    return pairs.map(([pk,sk])=>found.get(id(pk,sk)));
  }
  async function members(pk,limit) {
    const result=await call('Query',{ConsistentRead:true,KeyConditionExpression:'pk = :pk',ExpressionAttributeValues:{':pk':s(pk)},Limit:limit});
    if (result.LastEvaluatedKey && Object.keys(result.LastEvaluatedKey).length) throw Error('Push room membership exceeds the supported bound');
    return (result.Items??[]).map(unpack);
  }
  async function claim(event,user,id) {
    const sk=createHash('sha256').update(JSON.stringify([event,user,id])).digest('base64url');
    const time=now();
    const token=leaseId();
    try {
      await call('UpdateItem',{Key:key('push-delivery',sk),
        ConditionExpression:'attribute_not_exists(outcome) AND (attribute_not_exists(lease_until) OR lease_until <= :now)',
        UpdateExpression:'SET lease_token = :token, lease_until = :until, expires = :expires',
        ExpressionAttributeValues:{':now':n(time),':token':s(token),':until':n(time+120000),':expires':n(Math.floor(time/1000)+7*86400)}});
      return {state:'claimed',sk,token};
    } catch (error) {
      if (!conditional(error)) throw error;
      return {state:(await get('push-delivery',sk))?.outcome?'completed':'busy'};
    }
  }
  const leaseUpdate=(claim,result)=>({TableName:table,Key:key('push-delivery',claim.sk),ConditionExpression:'lease_token = :token',
    UpdateExpression:`${result?'SET outcome = :outcome ':''}REMOVE lease_token, lease_until`,
    ExpressionAttributeValues:{':token':s(claim.token),...(result?{':outcome':s(result)}:{})}});
  const complete=(claim,result)=>request('UpdateItem',leaseUpdate(claim,result));
  const retry=claim=>request('UpdateItem',leaseUpdate(claim));
  async function reject(claim,{user,pusher_id:id,registration}) {
    for (let attempt=0;attempt<4;attempt++) {
      const pk=`pushers#${user}`;
      const [pusherRow,ownerRow]=await Promise.all([get(pk,'data'),get('push-owners',id)]);
      const pushers=JSON.parse(pusherRow?.json??'{}');
      const owners=JSON.parse(ownerRow?.json??'[]');
      // A late response may refer to a pusher that has been replaced. Never
      // remove that newer registration or another user's ownership.
      if (!isDeepStrictEqual(pushers[id],registration) || !owners.includes(user)) return complete(claim,'rejected');
      delete pushers[id];
      const change=(pk,sk,before,after)=>({Update:{TableName:table,Key:key(pk,sk),
        ConditionExpression:'#json = :before',UpdateExpression:'SET #json = :after',ExpressionAttributeNames:{'#json':'json'},
        ExpressionAttributeValues:{':before':s(before),':after':s(JSON.stringify(after))}}});
      try {
        await request('TransactWriteItems',{TransactItems:[{Update:leaseUpdate(claim,'rejected')},
          change(pk,'data',pusherRow.json,pushers),change('push-owners',id,ownerRow.json,owners.filter(owner=>owner!==user))]});
        return;
      } catch (error) {
        if (error.name!=='TransactionCanceledException') throw error;
        if ((await get('push-delivery',claim.sk))?.lease_token!==claim.token) throw Error('Delivery claim was lost');
      }
    }
    throw Error('Push registration changed during gateway rejection handling');
  }
  return {get,getMany,members,claim,retry,complete,reject};
}
