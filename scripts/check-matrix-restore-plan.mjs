// Check a saved OpenTofu plan before an operator applies it. This never applies
// plans or changes AWS resources. Keep the plan and its state in private storage.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {resolve} from 'node:path';

const [phase,plan,source,destination,at,extra] = process.argv.slice(2);
const tableName = name=>/^[A-Za-z0-9_.-]{3,255}$/.test(name??'');
if (extra || !['create','destroy'].includes(phase) || !plan || !tableName(source) || !tableName(destination) || source===destination
    || !Number.isFinite(Date.parse(at))) {
  throw Error('Usage: node scripts/check-matrix-restore-plan.mjs <create|destroy> <saved-plan> <source-table> <temporary-table> <restore-at>');
}
const document = JSON.parse(execFileSync('tofu',['-chdir=infra/examples/restore','show','-json',resolve(plan)],{
  encoding:'utf8',timeout:15000,maxBuffer:4*1024*1024,stdio:['ignore','pipe','pipe'],
}));
assert.equal(document.errored,false,'Plan has errors');
// OpenTofu 1.12 omits `complete`; newer formats can explicitly mark a partial plan.
assert.ok(document.complete===undefined || document.complete===true,'Plan is incomplete');
assert.equal((document.deferred_changes??[]).length,0,'Plan contains deferred resource changes');
const changes = (document.resource_changes??[]).filter(resource=>resource.mode==='managed' && resource.change.actions.some(action=>action!=='no-op'));
assert.equal(changes.length,1,'Expected exactly one managed resource change');
const [table] = changes;
assert.equal(table.address,'module.restore.aws_dynamodb_table.matrix');
assert.equal(table.type,'aws_dynamodb_table');
assert.equal(table.change.importing,undefined,'Do not import an existing table');
assert.equal(table.previous_address,undefined,'Do not move an existing table');
assert.deepEqual(table.change.actions,[phase==='create'?'create':'delete']);
const values = phase==='create'?table.change.after:table.change.before;
assert.equal(values.name,destination,'Temporary table name must match');
assert.equal(values.restore_source_name,source,'Restore source must match');
assert.equal(Date.parse(values.restore_date_time),Date.parse(at),'Restore timestamp must match');
console.log(`PASS: plan would ${phase} only the specified temporary DynamoDB restore table`);
