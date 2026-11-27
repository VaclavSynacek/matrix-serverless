import {notify} from './gateway.mjs';
import {resolvePush} from './resolve.mjs';

// Dependencies are injected so the local test never sends a real push. The
// durable store owns conditional claims and completion by lease token.
export function consumer({store,server,send=notify,resolve=resolvePush,onFailure=()=>{}}) {
  async function deliver(id) {
    const deliveries = await resolve(id,{store,server});
    let failed=false;
    for (const delivery of deliveries) {
      try { await deliverDevice(id,delivery); } catch { failed=true; }
    }
    if (failed) throw Error('Incomplete push fanout');
  }

  async function deliverDevice(id,delivery) {
      const claim = await store.claim(id,delivery.user,delivery.pusher_id);
      if (claim.state==='completed') return;
      if (claim.state!=='claimed') throw Error('Another worker is processing this notification');
      let result;
      try { result = await send(delivery.event,delivery.pusher); }
      catch { result = 'retry'; }
      if (result==='retry') {
        await store.retry(claim);
        throw Error('Retryable push delivery failure');
      }
      if (!['accepted','rejected','failed'].includes(result)) throw Error('Unexpected push result');
      if (result==='rejected') await store.reject(claim,delivery);
      else await store.complete(claim,result);
  }

  return async event=>{
    const batchItemFailures=[];
    for (const record of event.Records) {
      try {
        const {event_id:id} = JSON.parse(record.body);
        await deliver(id);
      } catch {
        // Do not log request bodies, push tokens, or transport exception text.
        onFailure(record.messageId);
        batchItemFailures.push({itemIdentifier:record.messageId});
      }
    }
    return {batchItemFailures};
  };
}
