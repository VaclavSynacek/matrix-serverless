// Read-only review of the final resource graph in `tofu show -json` output.
// This is a baseline policy, not a price estimate or a review of external resources.
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';

const baseline = new Set(`terraform_data aws_cloudfront_distribution aws_cloudfront_origin_access_control
aws_cloudwatch_log_group aws_dynamodb_table aws_dynamodb_table_item aws_iam_role aws_iam_role_policy
aws_lambda_event_source_mapping aws_lambda_function aws_lambdaweb_function aws_lambdaweb_function_endpoint
aws_lambdaweb_function_revision aws_lambdaweb_resource_policy aws_route53_record aws_s3_bucket
aws_s3_bucket_lifecycle_configuration aws_s3_bucket_policy aws_s3_bucket_public_access_block
aws_s3_bucket_versioning aws_s3_object aws_sqs_queue`.split(/\s+/));
const monitoring = new Set(['aws_cloudwatch_metric_alarm','aws_cloudwatch_log_metric_filter']);
function* resources(module) {
  for (const resource of module.resources??[]) if (resource.mode==='managed') yield resource;
  for (const child of module.child_modules??[]) yield* resources(child);
}

export function checkFamilyCostPlan(plan,{allowPushAlarms=false}={}) {
  const root=plan?.planned_values?.root_module;
  if (!/^1\./.test(plan?.format_version??'') || !root || plan.errored || plan.complete===false || plan.deferred_changes?.length) {
    throw Error('Expected a complete OpenTofu JSON plan');
  }
  const counts={resources:0,tables:0,monitoring:0};
  for (const {type,values} of resources(root)) {
    counts.resources++;
    if (monitoring.has(type) && allowPushAlarms) { counts.monitoring++; continue; }
    if (!baseline.has(type)) throw Error(`Managed resource type needs cost review: ${type}`);
    if (type==='aws_dynamodb_table') {
      if (values?.billing_mode!=='PAY_PER_REQUEST' || values.replica?.length) throw Error('Expected a single-region, on-demand DynamoDB table');
      counts.tables++;
    }
    if (type==='aws_cloudfront_distribution' && (values?.pricing_plan_id || values?.anycast_ip_list_id)) {
      throw Error('Review CloudFront flat-rate pricing or dedicated IPs separately');
    }
  }
  if (counts.tables!==1) throw Error('Expected exactly one managed family DynamoDB table');
  return counts;
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  try {
    const args=process.argv.slice(2);
    if (args.length>1 || (args.length && args[0]!=='--allow-push-alarms')) {
      throw Error('Usage: tofu show -json <saved-plan> | node scripts/check-family-cost-plan.mjs [--allow-push-alarms]');
    }
    let plan;
    try { plan=JSON.parse(readFileSync(0,'utf8')); } catch { throw Error('Invalid OpenTofu JSON input'); }
    const result=checkFamilyCostPlan(plan,{allowPushAlarms:args.length===1});
    console.log(`PASS: reviewed ${result.resources} managed resources; ${result.tables} on-demand table; ${result.monitoring} optional monitoring resources.`);
    console.log('Review request, storage and optional monitoring charges separately. No resources were changed.');
  } catch (error) { console.error(error.message); process.exitCode=1; }
}
