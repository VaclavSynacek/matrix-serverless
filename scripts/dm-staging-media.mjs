// AWS staging smoke test for the authenticated Matrix media path.
import assert from 'node:assert/strict';
import { createCipheriv, createDecipheriv, createHash, randomBytes } from 'node:crypto';
import { readFile } from 'node:fs/promises';

const [origin, profiles, mode] = process.argv.slice(2);
const url = new URL(origin);
assert.equal(url.protocol,'https:');
assert.ok(url.hostname.endsWith('.cloudfront.net'));
assert.ok(mode===undefined || mode==='--max');
const deployment = JSON.parse(await readFile(`${profiles}/staging.tfvars.json`,'utf8'));
assert.equal(deployment.dm_test_server_name,url.hostname,'Use the origin paired with these test credentials');
const call = (path,{token,method='GET',headers={},body,duplex}={}) => fetch(url.origin+path,{
  method,redirect:'error',signal:AbortSignal.timeout(55000),headers:{...headers,...(token && {authorization:`Bearer ${token}`})},body,duplex,
});
async function login(user) {
  const password = await readFile(`${profiles}/${user}/password`,'utf8');
  const response = await call('/_matrix/client/v3/login',{method:'POST',headers:{'content-type':'application/json'},
    body:JSON.stringify({type:'m.login.password',identifier:{type:'m.id.user',user},password})});
  assert.equal(response.status,200,`login ${user}`);
  return (await response.json()).access_token;
}
const [uploader,receiver] = await Promise.all(['charlie','delta'].map(login));
const config = await call('/_matrix/client/v1/media/config',{token:uploader});
assert.equal(config.status,200);
const limit = (await config.json())['m.upload.size'];
assert.equal(limit,50*1024*1024);
const size = mode==='--max' ? limit : 6*1024*1024;
const key = randomBytes(32);
const iv = randomBytes(16);
const plainHash = createHash('sha256');
const cipherHash = createHash('sha256');
const cipher = createCipheriv('aes-256-ctr',key,iv);
async function* attachment() {
  for (let remaining=size;remaining>0;) {
    const clear = randomBytes(Math.min(1024*1024,remaining));
    remaining-=clear.length;
    plainHash.update(clear);
    const encrypted = cipher.update(clear);
    cipherHash.update(encrypted);
    yield encrypted;
  }
  assert.equal(cipher.final().length,0);
}
const upload = '/_matrix/media/v3/upload?filename=fixture.bin';
const deniedUpload = await call(upload,{method:'POST',body:'should not be stored'});
assert.equal(deniedUpload.status,401);
await deniedUpload.body?.cancel();
const response = await call(upload,{method:'POST',token:uploader,duplex:'half',body:attachment(),headers:{'content-type':'application/octet-stream','content-length':String(size)}});
assert.equal(response.status,200,'encrypted upload');
const mxc = /^mxc:\/\/([^/]+)\/([A-Za-z0-9_-]{43})$/.exec((await response.json()).content_uri);
assert.equal(mxc?.[1],url.hostname);
const id = mxc[2];
const path = `/_matrix/client/v1/media/download/${url.hostname}/${id}`;
const unauthenticated = await call(path);
assert.equal(unauthenticated.status,401);
await unauthenticated.body?.cancel();
const legacyPath = `/_matrix/media/v3/download/${url.hostname}/${id}`;
for (const [token, status] of [[undefined,404],['invalid-staging-media-token',401]]) {
  const denied = await call(legacyPath,{token});
  assert.equal(denied.status,status,'legacy media must require a valid bearer token');
  await denied.body?.cancel();
}
const expectedCipher = cipherHash.digest('hex');
const expectedClear = plainHash.digest('hex');
for (const downloadPath of [`${path}/fixture.html`,legacyPath]) {
  const download = await call(downloadPath,{token:receiver});
  assert.equal(download.status,200);
  assert.equal(download.headers.get('content-type'),'application/octet-stream');
  assert.equal(download.headers.get('content-disposition'),'attachment');
  assert.equal(download.headers.get('cache-control'),'private, no-store');
  const decipher = createDecipheriv('aes-256-ctr',key,iv);
  const downloadedHash = createHash('sha256');
  const clearHash = createHash('sha256');
  let received=0;
  for await (const chunk of download.body) {
    received+=chunk.length;
    downloadedHash.update(chunk);
    clearHash.update(decipher.update(chunk));
  }
  clearHash.update(decipher.final());
  assert.equal(received,size);
  assert.equal(downloadedHash.digest('hex'),expectedCipher);
  assert.equal(clearHash.digest('hex'),expectedClear);
}
async function* oversized() {
  const block = Buffer.alloc(1024*1024);
  for(let remaining=limit+1;remaining>0;remaining-=block.length) yield block.subarray(0,Math.min(block.length,remaining));
}
const tooBig = await call(upload,{method:'POST',token:uploader,duplex:'half',body:oversized(),headers:{'content-length':String(limit+1)}});
assert.equal(tooBig.status,413);
assert.equal((await tooBig.json()).errcode,'M_TOO_LARGE');
console.log(`PASS: ${size} encrypted bytes through CloudFront and S3; modern and legacy downloads, local decryption, bearer enforcement and upload limit`);
