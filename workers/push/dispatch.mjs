// DynamoDB Streams -> SQS, carrying only the candidate key. The consumer
// performs strongly consistent reads and never trusts the stream payload.
export function dispatcher({enqueue,onFailure=()=>{}}) {
  return async event=>{
    const batchItemFailures=[];
    for (const record of event.Records) {
      if (record.eventName!=='INSERT' || record.dynamodb?.Keys?.pk?.S!=='push-outbox') continue;
      try {
        const id=record.dynamodb.Keys.sk?.S;
        if (typeof id!=='string' || !/^\$[A-Za-z0-9_-]{43}$/.test(id)) throw Error('Invalid candidate event ID');
        await enqueue(JSON.stringify({event_id:id}));
      } catch {
        const sequence=record.dynamodb.SequenceNumber;
        if (!sequence) throw Error('Invalid stream record sequence');
        onFailure(sequence);
        batchItemFailures.push({itemIdentifier:sequence});
        break; // Keep the DynamoDB shard checkpoint on the failed insert.
      }
    }
    return {batchItemFailures};
  };
}
