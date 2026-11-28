import assert from 'node:assert/strict';
import {test} from 'node:test';
import {checkFamilyRollbackPlan} from '../../scripts/check-family-rollback-plan.mjs';

const digest='b'.repeat(64);
const currentDigest='c'.repeat(64);
const function_name='family-matrix';
function fixture() {
  const revision=(key,revision_id)=>({function_name,revision_id,
    build_config:[{runtime_config:[{runtime:'nodejs26.x'}],code_config:[{s3_object:[{bucket:'family-code',key,version_id:'known-version'}]}]}],
    service_config:[{execution_role_arn:'same-role',environment_variables:{MATRIX_DM_SERVER:'chat.example.org',MATRIX_DM_TABLE:'family-matrix'}}],
  });
  const endpoint={function_name,auth_type:'IamAuth',endpoint_name:'matrix'};
  const change=(type,actions,before,after,after_unknown)=>({mode:'managed',type,address:`module.family.${type}.matrix`,change:{actions,before,after,after_unknown}});
  return {format_version:'1.2',errored:false,resource_changes:[
    {...change('aws_lambdaweb_function_revision',['no-op'],null,revision(`native/rollback/${digest}.zip`,'previous'),{}),address:'module.family.aws_lambdaweb_function_revision.rollback[0]'},
    change('aws_lambdaweb_function_endpoint',['update'],{...endpoint,revision_weight:[{revision_id:'old',weight:100}]},
      {...endpoint,revision_weight:[{revision_id:'previous',weight:100}]},{}),
    change('aws_lambdaweb_function_revision',['no-op'],null,revision(`native/${currentDigest}.zip`,'old'),{}),
  ]};
}

test('accepts only a retained, content-addressed rollback with unchanged service configuration',()=>{
  assert.doesNotThrow(()=>checkFamilyRollbackPlan(fixture(),digest));
  assert.throws(()=>checkFamilyRollbackPlan(fixture(),'c'.repeat(64)),/approved versioned/);
});

test('forward switches require the approved current ZIP and start on the retained rollback revision',()=>{
  const plan=fixture();
  const endpoint=plan.resource_changes[1].change;
  [endpoint.before,endpoint.after]=[endpoint.after,endpoint.before];
  assert.doesNotThrow(()=>checkFamilyRollbackPlan(plan,currentDigest,{direction:'forward'}));
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest,{direction:'forward'}),/approved versioned/);
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/all traffic/);
  assert.throws(()=>checkFamilyRollbackPlan(fixture(),currentDigest,{direction:'forward'}),/all traffic/);
});

test('staging mode permits only the disposable managed stack and its retained native ZIP',()=>{
  const plan=fixture();
  for (const row of plan.resource_changes) {
    row.address=row.address.replace('module.family.','').replace(/\.matrix$/,'.probe');
    for (const side of [row.change.before,row.change.after].filter(Boolean)) {
      side.function_name='matrix-g0-native';
      const env=side.service_config?.[0].environment_variables;
      if (env) Object.assign(env,{MATRIX_DM_TABLE:'matrix-g0-dm-test',MATRIX_DM_SERVER:'fixture.cloudfront.net',MATRIX_MANAGED_USERS:'true'});
    }
  }
  const oldRevision=plan.resource_changes[0].change.after;
  oldRevision.build_config[0].code_config[0].s3_object[0].key=`native/${digest}.zip`;
  assert.doesNotThrow(()=>checkFamilyRollbackPlan(plan,digest,{staging:true}));
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/only an in-place/);
  oldRevision.service_config[0].environment_variables.MATRIX_DM_SERVER='chat.example.org';
  assert.throws(()=>checkFamilyRollbackPlan(plan,currentDigest,{staging:true,direction:'forward'}),/disposable managed/);
});

test('refuses changes to other resources, incomplete plans and state moves',()=>{
  const plan=fixture();
  plan.resource_changes.push({mode:'managed',type:'aws_dynamodb_table',change:{actions:['update']}});
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/only an in-place/);
  assert.throws(()=>checkFamilyRollbackPlan({...fixture(),complete:false},digest),/complete/);
  plan.resource_changes[3].change.actions=['no-op'];
  plan.resource_changes[3].previous_address='old.table';
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/must not move/);
});

test('refuses environment drift, uncertain settings and replacement of the endpoint',()=>{
  for (const change of [
    ([r])=>{r.change.after.service_config[0].environment_variables.MATRIX_DM_TABLE='another-table';},
    ([r])=>{r.change.after_unknown.service_config=true;},
    ([r])=>{r.change.after.build_config[0].runtime_config[0].runtime='nodejs24.x';},
  ]) {
    const plan=fixture();change(plan.resource_changes);
    assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/cannot change/);
  }
  const plan=fixture();plan.resource_changes[1].change.actions=['delete','create'];
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/in-place/);
});

test('refuses traffic splits and an unresolved artifact version',()=>{
  const plan=fixture();plan.resource_changes[1].change.after.revision_weight[0].weight=50;
  assert.throws(()=>checkFamilyRollbackPlan(plan,digest),/all traffic/);
  const wrongRevision=fixture(); wrongRevision.resource_changes[1].change.after.revision_weight[0].revision_id='other';
  assert.throws(()=>checkFamilyRollbackPlan(wrongRevision,digest),/all traffic/);
  const other=fixture(); delete other.resource_changes[0].change.after.build_config[0].code_config[0].s3_object[0].version_id;
  assert.throws(()=>checkFamilyRollbackPlan(other,digest),/versioned/);
});
