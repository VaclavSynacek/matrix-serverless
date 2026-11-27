// Read-only preflight: check an explicit restore point against DynamoDB's available window.
import {execFileSync} from 'node:child_process';

const [table,at,extra] = process.argv.slice(2);
if (extra || !/^[A-Za-z0-9_.-]{3,255}$/.test(table??'') || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,3})?Z$/.test(at??'') || !Number.isFinite(Date.parse(at))) {
  throw Error('Usage: node scripts/check-matrix-restore-window.mjs <source-table> <UTC restore timestamp>');
}
const raw = execFileSync('aws',['dynamodb','describe-continuous-backups','--table-name',table,'--output','json','--no-cli-pager'],{
  encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe'],
});
const window = JSON.parse(raw).ContinuousBackupsDescription?.PointInTimeRecoveryDescription;
if (window?.PointInTimeRecoveryStatus!=='ENABLED') throw Error('Point-in-time recovery is not enabled on the source table');
const earliest = Date.parse(window.EarliestRestorableDateTime);
const latest = Date.parse(window.LatestRestorableDateTime);
if (!Number.isFinite(earliest) || !Number.isFinite(latest) || earliest>latest) throw Error('DynamoDB has not reported a usable restore window');
const requested = Date.parse(at);
if (requested<earliest || requested>latest) {
  throw Error(`Restore point is outside the available window: ${new Date(earliest).toISOString()} through ${new Date(latest).toISOString()}`);
}
console.log(`PASS: ${at} is in the source table's available restore window`);
