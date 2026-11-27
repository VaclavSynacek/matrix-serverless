// Prepare an isolated, disposable roster test; never run this on a production stack.
import { execFileSync } from 'node:child_process';
import { access, mkdir, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';

const [mode, value, table] = process.argv.slice(2);
const users = {charlie:{display_name:'Charlie'},delta:{display_name:'Delta'}};
process.umask(0o077);
if (mode === 'prepare') {
  const url = new URL(value);
  if (url.protocol !== 'https:' || !url.hostname.endsWith('.cloudfront.net')) throw Error('Expected disposable staging origin');
  await mkdir('artifacts',{recursive:true});
  const path = await mkdtemp(resolve('artifacts/managed-staging-'));
  await writeFile(`${path}/staging.tfvars.json`,JSON.stringify({
    dm_test_server_name:url.hostname,dm_test_encrypted:true,experimental_rooms:true,users,
  }));
  console.log(path);
} else if (mode === 'bind' && value && table) {
  const path = `${value}/staging.tfvars.json`;
  const vars = JSON.parse(await readFile(path,'utf8'));
  const url = new URL(table);
  if (url.protocol !== 'https:' || !/^[a-z0-9]+\.cloudfront\.net$/.test(url.hostname) || url.href!==`${url.origin}/`) {
    throw Error('Expected an AWS-assigned disposable CloudFront origin');
  }
  if (vars.dm_test_server_name!=='unassigned-fixture.cloudfront.net' && vars.dm_test_server_name!==url.hostname) {
    throw Error('Refusing to change an already bound Matrix server name');
  }
  vars.dm_test_server_name = url.hostname;
  await writeFile(path,JSON.stringify(vars));
  console.log('Bound the disposable roster to its assigned CloudFront hostname.');
} else if (mode === 'issue' && table === 'matrix-g0-dm-test') {
  for (const user of Object.keys(users)) {
    await mkdir(`${value}/${user}`,{recursive:true});
    const file = `${value}/${user}/password`;
    if (await access(file).then(()=>true,()=>false)) continue;
    let output;
    try {
      output = execFileSync('script',['-q','-e','--echo','never','-c',`node scripts/account-password.mjs issue ${table} ${user}`,'/dev/null'], {
        env:{...process.env,AWS_REGION:'eu-central-1',AWS_DEFAULT_REGION:'eu-central-1'},encoding:'utf8',stdio:['ignore','pipe','pipe'],timeout:30000,
      });
    } catch (err) {
      if (!/Password:/.test(String(err.stdout))) console.error(String(err.stdout ?? '').trim());
      throw Error(`Could not issue staging password for ${user}`);
    }
    const password = output.match(/^Password: ([a-zA-Z0-9_-]+)\r?$/m)?.[1];
    if (!password) throw Error(`Could not read staging password for ${user}`);
    await writeFile(file,password,{flag:'wx',mode:0o600});
  }
  console.log('Issued passwords for disposable managed staging accounts.');
} else throw Error('Use prepare <staging-origin>, bind <profile-directory> <assigned-origin>, or issue <profile-directory> matrix-g0-dm-test');
