// Operator tool: issue an initial password or reset credentials for an existing roster entry.
import { execFileSync } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const [mode, table, user, extra] = process.argv.slice(2);
if (extra || !['issue','reset'].includes(mode) || !/^[A-Za-z0-9_.-]{3,255}$/.test(table ?? '') || !/^[a-z0-9][a-z0-9._=-]{0,63}$/.test(user ?? '')) {
  throw Error('Usage: node scripts/account-password.mjs <issue|reset> <dynamodb-table> <localpart>');
}
if (!process.stdout.isTTY) throw Error('Run this command interactively; it prints a password.');
const key = pk => ({pk:{S:pk}, sk:{S:user}});
const dir = mkdtempSync(join(tmpdir(),'matrix-account-'));
const path = join(dir,'input.json');
function aws(operation, input) {
  writeFileSync(path,JSON.stringify(input),{mode:0o600});
  return JSON.parse(execFileSync('aws',['dynamodb',operation,'--cli-input-json',`file://${path}`,'--no-cli-pager'], {encoding:'utf8',stdio:['ignore','pipe','inherit']}) || '{}');
}
try {
  const get = pk => aws('get-item',{TableName:table,Key:key(pk),ConsistentRead:true}).Item;
  const activation = get('roster')?.activation?.S;
  if (!activation) throw Error('Account is not provisioned; add it to users and apply OpenTofu first.');
  const prior = get('credential');
  if (mode === 'issue' && prior?.activation?.S === activation) throw Error('This account already has a password; use reset explicitly.');
  if (mode === 'reset' && prior?.activation?.S !== activation) throw Error('No current password to reset; use issue instead.');
  const password = randomBytes(24).toString('base64url');
  const verifier = execFileSync('target/debug/examples/dm_password_hash',{input:password,encoding:'utf8',stdio:['pipe','pipe','inherit']}).trim();
  if (!verifier.startsWith('$argon2id$')) throw Error('Expected Argon2id verifier');
  const put = {
    TableName:table, Item:{...key('credential'),activation:{S:activation},epoch:{S:randomUUID()},password_hash:{S:verifier}},
    ...(prior ? {ConditionExpression:'#epoch = :old AND password_hash = :verifier',ExpressionAttributeNames:{'#epoch':'epoch'},ExpressionAttributeValues:{':old':prior.epoch,':verifier':prior.password_hash}} : {ConditionExpression:'attribute_not_exists(pk)'}),
  };
  aws('transact-write-items',{TransactItems:[
    {ConditionCheck:{TableName:table,Key:key('roster'),ConditionExpression:'activation = :generation',ExpressionAttributeValues:{':generation':{S:activation}}}},
    {Put:put},
  ]});
  console.log(`Username: ${user}\nPassword: ${password}\nShare privately with the homeserver URL. Ask the recipient to choose a new password after signing in.`);
} finally { rmSync(dir,{recursive:true,force:true}); }
