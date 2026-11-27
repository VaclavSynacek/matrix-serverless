import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdirSync,mkdtempSync,writeFileSync,rmSync} from 'node:fs';
import {join} from 'node:path';
import {test} from 'node:test';
import {fileURLToPath} from 'node:url';

const root = fileURLToPath(new URL('../../',import.meta.url));
const at = '2026-11-27T12:00:00Z';
function fakeTool(t,name,response) {
  const artifacts = join(root,'artifacts');
  mkdirSync(artifacts,{recursive:true});
  const dir = mkdtempSync(join(artifacts,'matrix-restore-test-'));
  t.after(()=>rmSync(dir,{recursive:true,force:true}));
  writeFileSync(join(dir,name),`#!/bin/sh\nprintf '%s\\n' "$MOCK_RESPONSE"\n`,{mode:0o700});
  return (script,...args)=>spawnSync(process.execPath,[`scripts/${script}`,...args],{
    cwd:root,encoding:'utf8',timeout:5000,env:{...process.env,PATH:`${dir}:${process.env.PATH}`,MOCK_RESPONSE:JSON.stringify(response)},
  });
}
function window(status='ENABLED') {
  return {ContinuousBackupsDescription:{PointInTimeRecoveryDescription:{PointInTimeRecoveryStatus:status,
    EarliestRestorableDateTime:'2026-11-27T11:00:00Z',LatestRestorableDateTime:at}}};
}
function plan(action) {
  const values = {name:'matrix-temp',restore_source_name:'matrix-source',restore_date_time:at};
  return {errored:false,resource_changes:[{mode:'managed',type:'aws_dynamodb_table',address:'module.restore.aws_dynamodb_table.matrix',
    change:{actions:[action],[action==='create'?'after':'before']:values}}]};
}
const guard = (run,phase)=>run('check-matrix-restore-plan.mjs',phase,'mock.tfplan','matrix-source','matrix-temp',at);

test('accepts the latest restorable timestamp',t=>{
  const result = fakeTool(t,'aws',window())('check-matrix-restore-window.mjs','matrix-source',at);
  assert.equal(result.status,0,result.stderr);
});

test('rejects disabled recovery and out-of-window requests',t=>{
  const disabled = fakeTool(t,'aws',window('DISABLED'))('check-matrix-restore-window.mjs','matrix-source',at);
  assert.equal(disabled.status,1);
  assert.match(disabled.stderr,/not enabled/);
  const future = fakeTool(t,'aws',window())('check-matrix-restore-window.mjs','matrix-source','2026-11-27T12:00:01Z');
  assert.equal(future.status,1);
  assert.match(future.stderr,/outside the available window/);
});

for (const [phase,action] of [['create','create'],['destroy','delete']]) {
  test(`accepts an isolated temporary table ${phase} plan with the OpenTofu 1.12 JSON shape`,t=>{
    const result = guard(fakeTool(t,'tofu',plan(action)),phase);
    assert.equal(result.status,0,result.stderr);
  });
}

test('rejects cleanup plans that also delete a second table',t=>{
  const data = plan('delete');
  data.resource_changes.push({mode:'managed',address:'aws_dynamodb_table.source',change:{actions:['delete']}});
  const result = guard(fakeTool(t,'tofu',data),'destroy');
  assert.equal(result.status,1);
  assert.match(result.stderr,/exactly one managed resource change/);
});

test('rejects a replacement or deferred action',t=>{
  const replacement = plan('create');
  replacement.resource_changes[0].change.actions = ['create','delete'];
  assert.equal(guard(fakeTool(t,'tofu',replacement),'create').status,1);
  const deferred = {...plan('create'),deferred_changes:[{}]};
  const result = guard(fakeTool(t,'tofu',deferred),'create');
  assert.equal(result.status,1);
  assert.match(result.stderr,/deferred resource changes/);
});
