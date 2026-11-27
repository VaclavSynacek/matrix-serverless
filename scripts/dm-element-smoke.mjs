// Run against the local fixture or disposable managed AWS staging.
// A Chromium with DevTools listening on loopback is required. No real accounts.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';
import {createRequire} from 'node:module';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';

const [port,profiles,mode] = process.argv.slice(2);
if (!/^\d{4,5}$/.test(port??'') || !profiles || (mode!==undefined && mode!=='--staging')) {
  throw Error('Usage: node scripts/dm-element-smoke.mjs <CDP-port> <fixture-profile-dir> [--staging]');
}
const staging = mode==='--staging';
const [sender,receiver] = staging ? ['charlie','delta'] : ['alice','bob'];
if (staging) {
  const config = JSON.parse(await readFile(`${profiles}/staging.tfvars.json`,'utf8'));
  assert.match(config.dm_test_server_name,/^[a-z0-9]+\.cloudfront\.net$/);
  const element = await fetch('http://127.0.0.1:38083/config.json',{signal:AbortSignal.timeout(5000)});
  assert.ok(element.ok);
  assert.equal((await element.json()).default_server_config['m.homeserver'].base_url,`https://${config.dm_test_server_name}`);
}
const tools = process.env.BROWSER_TOOLS_DIR ?? `${process.env.HOME}/.agents/skills/browser-tools`;
const {connect} = createRequire(`${tools}/package.json`)('puppeteer-core');
const browser = await connect({browserURL:`http://localhost:${port}`});
const origin = 'http://127.0.0.1:38083';
const room = staging ? 'Disposable staged private room' : 'Alice & Bob (test only)';
const contexts = [];
let work;
let passed = false;
try {
  async function open(user) {
    const ctx = await browser.createBrowserContext();
    contexts.push(ctx);
    const page = await ctx.newPage();
    // Observe only the test attachment's AES-CTR decryption output. Chromium
    // may suppress Element's sandboxed automatic file save in this harness.
    if (user===receiver) await page.evaluateOnNewDocument(() => {
      if (window!==window.top || !globalThis.crypto?.subtle) return;
      const decrypt = SubtleCrypto.prototype.decrypt;
      SubtleCrypto.prototype.decrypt = async function(algorithm,key,ciphertext) {
        const clear = await decrypt.call(this,algorithm,key,ciphertext);
        if (algorithm?.name==='AES-CTR' && clear.byteLength===53) {
          const output = new TextDecoder().decode(clear);
          if (output.startsWith('Disposable Element encryption test.')) globalThis.__elementAttachmentTest = output;
        }
        return clear;
      };
    });
    await page.goto(`${origin}/#/login`,{waitUntil:'domcontentloaded'});
    await page.waitForSelector('#mx_LoginForm_username',{timeout:15000});
    await page.type('#mx_LoginForm_username',user);
    await page.type('#mx_LoginForm_password',await readFile(`${profiles}/${user}/password`,'utf8'));
    const keysReady = page.waitForResponse(r=>new URL(r.url()).pathname==='/_matrix/client/v3/keys/upload'&&r.request().method()==='POST'&&r.ok(),{timeout:20000});
    // Consume early rejection even if the login itself fails first.
    keysReady.catch(()=>{});
    const [login] = await Promise.all([
      page.waitForResponse(r=>new URL(r.url()).pathname==='/_matrix/client/v3/login'&&r.request().method()==='POST',{timeout:15000}),
      page.click('input.mx_Login_submit'),
    ]);
    assert.equal(login.status(),200,`Element login for ${user}`);
    let roomEntry;
    try {
      const handle = await page.waitForFunction(name=>[...document.querySelectorAll('.mx_RoomListItemView')].find(item=>item.textContent.includes(name)),{timeout:20000},room);
      roomEntry = handle.asElement();
    } catch (error) {
      console.error(`Element room did not appear for ${user}:`,await page.evaluate(()=>document.body.innerText.slice(0,500)));
      throw error;
    }
    assert.ok(roomEntry);
    await roomEntry.click();
    await page.waitForSelector('[aria-label="Attachment"]',{timeout:12000});
    await keysReady;
    return page;
  }
  const alice = await open(sender);
  const bob = await open(receiver);
  await mkdir('artifacts',{recursive:true});
  work = await mkdtemp(resolve('artifacts/element-file-'));
  const filename = `u${randomBytes(3).toString('hex')}.txt`;
  const file = `${work}/${filename}`;
  const original = Buffer.from('Disposable Element encryption test. No private data.\n');
  await writeFile(file,original);
  const downloads = `${work}/downloads`;
  await mkdir(downloads);
  const cdp = await bob.createCDPSession();
  await cdp.send('Browser.setDownloadBehavior',{behavior:'allow',browserContextId:bob.browserContext().id,downloadPath:downloads});
  const input = await alice.$('input[type=file][multiple]');
  assert.ok(input);
  await input.uploadFile(file);
  await alice.waitForSelector('button.mx_Dialog_primary',{timeout:12000});
  const [upload,send] = await Promise.all([
    alice.waitForResponse(r=>new URL(r.url()).pathname==='/_matrix/media/v3/upload'&&r.request().method()==='POST',{timeout:20000}),
    alice.waitForResponse(r=>new URL(r.url()).pathname.includes('/send/m.room.encrypted/')&&r.request().method()==='PUT',{timeout:20000}),
    alice.click('button.mx_Dialog_primary'),
  ]);
  assert.equal(upload.status(),200,'Element attachment upload');
  assert.equal(send.status(),200,'Encrypted room event send');
  const handle = await bob.waitForFunction(name=>[...document.querySelectorAll('.mx_MFileBody_info')].find(item=>item.textContent.includes(name)),{timeout:20000},filename)
    .catch(async error=>{console.error((await bob.evaluate(()=>document.body.innerText)).slice(-1000));throw error;});
  const downloadLink = handle.asElement();
  assert.ok(downloadLink);
  const [download] = await Promise.all([
    bob.waitForResponse(r=>new URL(r.url()).pathname.includes('/download/')&&r.request().method()==='GET',{timeout:12000}),
    downloadLink.click(),
  ]);
  assert.equal(download.status(),200,'Element attachment download');
  let data;
  for (let i=0;i<50;i++) {
    try {data=await readFile(`${downloads}/${filename}`);break;} catch (error) {if(error.code!=='ENOENT')throw error;}
    await sleep(200);
  }
  if (data) {
    assert.deepEqual(data,original,'Element must save the decrypted file byte for byte');
    console.log('PASS: two Element Web clients shared and saved a decrypted file');
  } else {
    const observed = await bob.evaluate(()=>globalThis.__elementAttachmentTest);
    assert.equal(observed,original.toString(),'Element must decrypt the exact bytes (disk save not required)');
    console.log('PASS: Element shared and decrypted a byte-exact file; Chromium disk save was not verified');
  }
  passed = true;
} finally {
  if (!passed || process.env.KEEP_ELEMENT_SMOKE!=='1') for (const ctx of contexts) await ctx.close();
  if (work) await rm(work,{recursive:true,force:true});
  browser.disconnect();
}
