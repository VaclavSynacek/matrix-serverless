// Read-only pre-cutover check. Keep the restored homeserver isolated and
// quiesce account/device administration on the authoritative source first.
import {execFileSync} from 'node:child_process';
import {pathToFileURL} from 'node:url';

const validTable = name => /^[A-Za-z0-9_.-]{3,255}$/.test(name??'');
const validUser = name => typeof name==='string' && /^[a-z0-9._=-]{1,64}$/.test(name);
const validDevice = name => typeof name==='string' && /^[A-Za-z0-9_-]{1,64}$/.test(name);

export async function checkRestoreAccess({source,restored,query}) {
  if (!validTable(source) || !validTable(restored) || source===restored) throw Error('Use two distinct DynamoDB tables');
  const roster=async table=>{
    const users = new Set();
    for await (const item of query(table,'roster')) {
      if (!validUser(item.sk?.S) || !item.activation?.S || users.has(item.sk.S)) throw Error('Malformed or duplicate roster row');
      users.add(item.sk.S);
    }
    return users;
  };
  const current = await roster(source);
  const target = await roster(restored);
  if (!current.size) throw Error('Authoritative roster is empty; refusing a vacuous pass');
  const missing = [...current].filter(user=>!target.has(user)).length;
  const stale = [...target].filter(user=>!current.has(user)).length;
  if (missing || stale) throw Error(`Restored roster mismatch: ${missing} missing, ${stale} stale`);

  const revoked=async function* (table,user) {
    for await (const item of query(table,`devices#${user}`)) {
      if (!validDevice(item.sk?.S)) throw Error('Malformed device ID');
      if (item.revoked_at!==undefined) {
        if (!/^\d+$/.test(item.revoked_at?.N??'')) throw Error('Malformed device revocation');
        yield item.sk.S;
      }
    }
  };
  let checked=0, unseen=0;
  for (const user of current) {
    const required=new Set();
    for await (const id of revoked(source,user)) required.add(id);
    if (!required.size) continue;
    checked+=required.size;
    for await (const id of revoked(restored,user)) required.delete(id);
    unseen+=required.size;
  }
  if (unseen) throw Error(`Restored table is missing ${unseen} known device revocation(s)`);
  return {users:current.size,revocations:checked};
}

function awsQuery(input) {
  try {
    const output=execFileSync('aws',['dynamodb','query','--no-paginate','--no-cli-pager','--output','json','--cli-input-json',JSON.stringify(input)],{
      encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe'],maxBuffer:2*1024*1024,
    });
    return JSON.parse(output);
  } catch (error) {
    const detail=String(error.stderr??'');
    if (/ExpiredToken|Unable to locate credentials|NoCredentials|InvalidClientTokenId/.test(detail)) throw Error('AWS credentials unavailable; refresh before retrying');
    throw Error('DynamoDB Query failed; verify the table, permissions, and AWS region');
  }
}

export async function* queryPartition(table,pk,request=awsQuery) {
  const roster=pk==='roster';
  let cursor;
  const seen=new Set();
  do {
    const result=await request({TableName:table,ConsistentRead:true,KeyConditionExpression:'pk = :pk',
      ExpressionAttributeValues:{':pk':{S:pk}},ProjectionExpression:roster?'sk,activation':'sk,revoked_at',
      ...(cursor?{ExclusiveStartKey:cursor}:{})});
    if (!Array.isArray(result.Items)) throw Error('Malformed DynamoDB Query response');
    yield* result.Items;
    cursor=result.LastEvaluatedKey;
    if (!cursor || !Object.keys(cursor).length) return;
    const key=cursor.sk?.S;
    if (cursor.pk?.S!==pk || typeof key!=='string' || seen.has(key)) throw Error('Invalid repeated DynamoDB Query cursor');
    seen.add(key);
  } while (true);
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  try {
    const [source,restored,extra]=process.argv.slice(2);
    if (!source || !restored || extra) throw Error('Usage: node scripts/check-matrix-restore-access.mjs <authoritative-table> <isolated-restored-table>');
    const {users,revocations}=await checkRestoreAccess({source,restored,query:queryPartition});
    console.log(`PASS: restored roster matches ${users} active accounts and includes ${revocations} known device revocations.`);
    console.log('Credential rotation, restored history, and media must be verified separately. No items were changed.');
  } catch (error) {
    console.error(error.message);
    process.exitCode=1;
  }
}
