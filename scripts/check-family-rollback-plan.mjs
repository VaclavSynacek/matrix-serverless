// Review a saved family plan after the rollback ZIP has already been retained.
// Consumes `tofu show -json` output; never applies or prints the plan's values.
import {isDeepStrictEqual} from 'node:util';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';

function requireThat(condition,message) { if (!condition) throw Error(message); }
const without=(value,...fields)=>Object.fromEntries(Object.entries(value??{}).filter(([key])=>!fields.includes(key)));
const equal=(a,b)=>isDeepStrictEqual(a,b);
const revisionType='aws_lambdaweb_function_revision';
const endpointType='aws_lambdaweb_function_endpoint';

export function checkFamilyRollbackPlan(plan,digest,{direction='rollback',staging=false}={}) {
  requireThat(direction==='rollback' || direction==='forward','Expected rollback or forward');
  requireThat(typeof digest==='string' && /^[a-f0-9]{64}$/.test(digest),'Specify the SHA-256 of the approved destination ZIP');
  requireThat(/^1\./.test(plan?.format_version??'') && plan.errored===false && plan.complete!==false
    && !plan.deferred_changes?.length && Array.isArray(plan.resource_changes),'Expected a complete OpenTofu JSON plan');
  const managed=plan.resource_changes.filter(row=>row.mode==='managed');
  requireThat(managed.every(row=>!row.previous_address && !row.change?.importing && !row.deposed),'Rollback must not move, import, or clean up deposed resources');
  const changes=managed.filter(row=>!equal(row.change?.actions,['no-op']));
  const endpoint=changes[0];
  const name=staging?'probe':'matrix';
  const suffix=`${endpointType}.${name}`;
  requireThat(changes.length===1 && endpoint?.type===endpointType && (staging?endpoint.address===suffix:endpoint.address?.endsWith(suffix))
    && equal(endpoint.change.actions,['update']),'Expected only an in-place homeserver endpoint update; retain the rollback revision separately first');
  const prefix=endpoint.address.slice(0,-suffix.length);
  const current=managed.find(row=>row.type===revisionType && row.address===`${prefix}${revisionType}.${name}`);
  const rollback=managed.find(row=>row.type===revisionType && row.address===`${prefix}${revisionType}.rollback[0]`);
  requireThat(current && rollback,'Expected both retained family revisions in the plan');
  const [source,destination]=direction==='rollback'?[current,rollback]:[rollback,current];
  const before=source.change.after, after=destination.change.after;
  const expectedKey=direction==='rollback' && !staging?`native/rollback/${digest}.zip`:`native/${digest}.zip`;
  if (staging) {
    const env=before?.service_config?.[0]?.environment_variables;
    requireThat(/^[-a-z0-9]+\.cloudfront\.net$/.test(env?.MATRIX_DM_SERVER??'') && env?.MATRIX_MANAGED_USERS==='true'
      && env.MATRIX_DM_TABLE==='matrix-g0-dm-test' && before.function_name==='matrix-g0-native',
      'Staging mode requires the disposable managed CloudFront homeserver');
  }
  const object=side=>side?.build_config?.[0]?.code_config?.[0]?.s3_object?.[0];
  const buildSettings=side=>side?.build_config?.map(config=>without(config,'code_config'));
  const serviceSettings=side=>side?.service_config?.map(config=>without(config,'telemetry_config_actual'));
  const configUnknown=(value)=>value===true || (value!==null && typeof value==='object' && Object.values(value).some(configUnknown));
  const unknownSettings=row=>{
    const unknown=row.change.after_unknown;
    return configUnknown(unknown?.build_config) || configUnknown(unknown?.service_config?.map?.(config=>without(config,'telemetry_config_actual')) ?? unknown?.service_config);
  };
  requireThat(before?.function_name && before.function_name===after?.function_name && equal(buildSettings(before),buildSettings(after))
    && equal(serviceSettings(before),serviceSettings(after)) && !unknownSettings(source) && !unknownSettings(destination)
    && equal(without(before,'build_config','service_config','arn','revision_id'),without(after,'build_config','service_config','arn','revision_id')),
    'Revision switch cannot change runtime, service configuration, or function identity');
  const old=object(before), next=object(after);
  requireThat(typeof before.revision_id==='string' && before.revision_id && typeof after.revision_id==='string' && after.revision_id!==before.revision_id
    && old?.bucket && next?.bucket===old.bucket && next?.version_id && next.key===expectedKey && next.key!==old.key,
    'Expected the approved versioned destination ZIP in the existing release bucket');
  const oldEndpoint=endpoint.change.before, newEndpoint=endpoint.change.after;
  requireThat(oldEndpoint?.function_name===before.function_name && newEndpoint?.auth_type==='IamAuth'
    && equal(without(oldEndpoint,'revision_weight'),without(newEndpoint,'revision_weight'))
    && oldEndpoint.revision_weight?.length===1 && oldEndpoint.revision_weight[0].revision_id===before.revision_id
    && oldEndpoint.revision_weight[0].weight===100 && newEndpoint.revision_weight?.length===1 && newEndpoint.revision_weight[0].weight===100
    && newEndpoint.revision_weight[0].revision_id===after.revision_id && !configUnknown(endpoint.change.after_unknown),
    'Expected the existing private endpoint to switch all traffic to the approved revision');
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  try {
    const [digest,...flags]=process.argv.slice(2);
    if(!digest || new Set(flags).size!==flags.length || flags.some(flag=>!['--forward','--staging'].includes(flag))) {
      throw Error('Usage: tofu show -json <saved-plan> | node scripts/check-family-rollback-plan.mjs <destination-zip-sha256> [--forward] [--staging]');
    }
    const direction=flags.includes('--forward')?'forward':'rollback';
    let plan;
    try { plan=JSON.parse(readFileSync(0,'utf8')); } catch { throw Error('Invalid OpenTofu JSON input'); }
    checkFamilyRollbackPlan(plan,digest,{direction,staging:flags.includes('--staging')});
    console.log(`PASS: endpoint-only ${direction} plan. Apply was not run; verify code/data compatibility separately.`);
  } catch(error) { console.error(error.message); process.exitCode=1; }
}
