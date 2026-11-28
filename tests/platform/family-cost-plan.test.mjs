import assert from 'node:assert/strict';
import {test} from 'node:test';
import {checkFamilyCostPlan} from '../../scripts/check-family-cost-plan.mjs';

const resource=(type,values={})=>({mode:'managed',type,values});
const table=resource('aws_dynamodb_table',{billing_mode:'PAY_PER_REQUEST',replica:[]});
const plan=(...entries)=>({format_version:'1.2',complete:true,planned_values:{root_module:{child_modules:[{child_modules:[{resources:entries}]}]}}});

test('nested on-demand resources pass and data sources are ignored',()=>{
  assert.deepEqual(checkFamilyCostPlan(plan(table,resource('aws_lambda_function'),resource('aws_sqs_queue'),{mode:'data',type:'aws_ec2_instance'})),
    {resources:3,tables:1,monitoring:0});
});

test('always-on and unknown managed services need explicit review',()=>{
  for (const type of ['aws_instance','aws_nat_gateway','aws_lambda_provisioned_concurrency_config','aws_new_service']) {
    assert.throws(()=>checkFamilyCostPlan(plan(table,resource(type))),/needs cost review/);
  }
});

test('pay-per-request storage and ordinary CloudFront are required',()=>{
  for (const values of [{billing_mode:'PROVISIONED'}, {}, {billing_mode:'PAY_PER_REQUEST',replica:[{region_name:'eu-west-1'}]}]) {
    assert.throws(()=>checkFamilyCostPlan(plan(resource('aws_dynamodb_table',values))),/on-demand/);
  }
  assert.throws(()=>checkFamilyCostPlan(plan(table,resource('aws_cloudfront_distribution',{anycast_ip_list_id:'dedicated'}))),/dedicated IPs/);
});

test('optional alarm costs require an explicit acknowledgment',()=>{
  const cost=plan(table,resource('aws_cloudwatch_metric_alarm'),resource('aws_cloudwatch_log_metric_filter'));
  assert.throws(()=>checkFamilyCostPlan(cost),/needs cost review/);
  assert.equal(checkFamilyCostPlan(cost,{allowPushAlarms:true}).monitoring,2);
  assert.throws(()=>checkFamilyCostPlan(plan(table,resource('aws_instance')),{allowPushAlarms:true}),/needs cost review/);
});

test('empty, incomplete and deferred plans do not count as a baseline review',()=>{
  assert.throws(()=>checkFamilyCostPlan(plan()),/exactly one/);
  assert.throws(()=>checkFamilyCostPlan({...plan(table),complete:false}),/complete/);
  assert.throws(()=>checkFamilyCostPlan({...plan(table),deferred_changes:[{}]}),/complete/);
});
