const { spawn } = require('node:child_process');
const { copyFileSync } = require('node:fs');
const assert = require('node:assert/strict');
copyFileSync('target/debug/libmatrix_native.so', 'bootstrap/matrix_native.node');
const server = spawn(process.execPath, ['bootstrap/index.js'], {
  env: { ...process.env, AWS_LAMBDA_HTTP_ENDPOINT: '127.0.0.1:31987' }, stdio: 'inherit'
});
(async () => {
  try {
    const url = 'http://127.0.0.1:31987';
    let ready = false;
    for (let i = 0; i < 100; i++) {
      try { assert.equal(await (await fetch(url + '/health/live')).text(), 'native-rust-listener'); ready = true; break; }
      catch { await new Promise(r => setTimeout(r, 100)); }
    }
    assert.ok(ready, 'listener starts within ten seconds');
    const start = Date.now();
    const held = Array.from({ length: 5 }, () => fetch(url + '/probe/hold').then(r => r.text()));
    assert.equal(await (await fetch(url + '/health/live')).text(), 'native-rust-listener');
    assert.ok(Date.now() - start < 2000, 'ordinary request not blocked by held requests');
    assert.deepEqual(await Promise.all(held), Array(5).fill('held-by-rust'));
    assert.ok(Date.now() - start >= 29000);
    console.log('PASS: native listener, five concurrent 30s waits, responsive health');
  } finally { server.kill('SIGTERM'); }
})().catch(e => { console.error(e); process.exitCode = 1; });
