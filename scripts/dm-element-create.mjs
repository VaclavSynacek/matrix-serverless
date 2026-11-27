// Run against `bash scripts/dm-element-local.sh --experimental-rooms`.
// This only uses disposable accounts and drives the unmodified Element UI.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {mkdtemp,readFile,rename,rm,writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import {randomUUID} from 'node:crypto';

const [port,profiles,extra] = process.argv.slice(2);
if (!/^\d{4,5}$/.test(port??'') || !profiles || extra) throw Error('Usage: node scripts/dm-element-create.mjs <CDP-port> <fixture-profiles>');
const tools = process.env.BROWSER_TOOLS_DIR ?? `${process.env.HOME}/.agents/skills/browser-tools`;
const {connect} = createRequire(`${tools}/package.json`)('puppeteer-core');
const browser = await connect({browserURL:`http://localhost:${port}`});
const contexts = [];
let attachmentDir;
const origin = 'http://127.0.0.1:38083';
const timeout = 20000;
const composerSelector = '[contenteditable="true"][role="textbox"], .mx_BasicMessageComposer_input[contenteditable="true"]';
const byText = async (page,selector,pattern) => {
  const handle = await page.waitForFunction((selector,source)=>[...document.querySelectorAll(selector)].find(element=>
    element.getClientRects().length && !element.matches(':disabled,[aria-disabled="true"]') && new RegExp(source,'i').test((element.getAttribute('aria-label')??element.textContent).trim())),{timeout},selector,pattern);
  return handle.asElement();
};
const waitResponse = (page,path,method) => page.waitForResponse(r=>new URL(r.url()).pathname.endsWith(path)&&r.request().method()===method,{timeout});
const encryptedSend = page => page.waitForResponse(r=>new URL(r.url()).pathname.includes('/send/m.room.encrypted/')&&r.request().method()==='PUT',{timeout});
const displays = (page,marker) => page.waitForFunction(text=>[...document.querySelectorAll('.mx_EventTile')].some(e=>e.innerText.includes(text)),{timeout},marker);
async function open(user) {
  const context = await browser.createBrowserContext(); contexts.push(context);
  const page = await context.newPage();
  if (user==='bob') await page.evaluateOnNewDocument(() => {
    if (window!==window.top || !globalThis.crypto?.subtle) return;
    const decrypt = SubtleCrypto.prototype.decrypt;
    SubtleCrypto.prototype.decrypt = async function(algorithm,key,ciphertext) {
      const clear = await decrypt.call(this,algorithm,key,ciphertext);
      if (algorithm?.name==='AES-CTR' && clear.byteLength===62) {
        const text = new TextDecoder().decode(clear);
        if (text.startsWith('Element DM attachment ')) globalThis.__dmAttachmentCleartext = text;
      }
      return clear;
    };
  });
  await page.goto(`${origin}/#/login`,{waitUntil:'domcontentloaded'});
  await page.waitForSelector('#mx_LoginForm_username',{timeout});
  await page.type('#mx_LoginForm_username',user);
  await page.type('#mx_LoginForm_password',await readFile(`${profiles}/${user}/password`,'utf8'));
  const ready = waitResponse(page,'/keys/upload','POST'); ready.catch(()=>{});
  const [login] = await Promise.all([waitResponse(page,'/login','POST'),page.click('input.mx_Login_submit')]);
  assert.equal(login.status(),200,`Login for ${user}`);
  assert.equal((await ready).status(),200,`Device key upload for ${user}`);
  return page;
}
try {
  const [alice,bob] = await Promise.all([open('alice'),open('bob')]);
  await (await byText(alice,'button,[role="button"]','^Start (a new |new )?chat$')).click();
  const entry = await alice.waitForSelector('[role="dialog"] input:not([type="checkbox"])',{timeout});
  const [search] = await Promise.all([waitResponse(alice,'/user_directory/search','POST'),entry.type('Bob')]);
  assert.equal(search.status(),200);
  await (await byText(alice,'[role="dialog"] button,[role="dialog"] [role="option"],[role="dialog"] [role="button"]','@bob:localhost$')).click();
  await (await byText(alice,'[role="dialog"] button,[role="dialog"] [role="button"],button','^Go$')).click();
  const composer = await alice.waitForSelector(composerSelector,{timeout});
  const marker = `Element-created encrypted chat ${randomUUID()}`;
  await composer.type(marker);
  const sent = encryptedSend(alice);
  sent.catch(()=>{});
  const [created] = await Promise.all([waitResponse(alice,'/createRoom','POST'),composer.press('Enter')]);
  assert.equal(created.status(),200,`Element createRoom failed: ${await created.text()} (local fixture request: ${created.request().postData()})`);
  assert.equal(JSON.parse(created.request().postData()).preset,'trusted_private_chat');
  const {room_id:room} = await created.json();
  assert.ok(room.startsWith('!'));
  // Open the room from its actual invite entry rather than a synthetic room URL.
  await (await byText(bob,'.mx_RoomListItemView','Alice')).click();
  const join = await byText(bob,'button,[role="button"]','^(Accept|Join|Start chatting)$');
  const accepted = bob.waitForResponse(r=>/\/(join\/|rooms\/.*\/join)/.test(new URL(r.url()).pathname)&&r.request().method()==='POST',{timeout});
  const [,joined] = await Promise.all([join.click(),accepted]);
  assert.equal(joined.status(),200);
  assert.equal((await sent).status(),200,'Element sent an encrypted event');
  await displays(bob,marker);
  console.log('PASS: stock Element found Bob, created an encrypted DM, and Bob accepted and decrypted the message');
  const reply = `Element encrypted reply ${randomUUID()}`;
  const replyBox = await bob.waitForSelector(composerSelector,{timeout});
  await replyBox.type(reply);
  const [response] = await Promise.all([encryptedSend(bob),replyBox.press('Enter')]);
  assert.equal(response.status(),200);
  await displays(alice,reply);
  for (const page of [alice,bob]) {
    // Reload the same browser profile, rather than logging in a new device.
    await page.reload({waitUntil:'domcontentloaded'});
    await displays(page,marker);
    await displays(page,reply);
  }
  console.log('PASS: Element exchanged encrypted messages both ways and decrypted the saved timeline after browser reload');
  const offlineMarker = `Element catch-up after disconnect ${randomUUID()}`;
  await bob.setOfflineMode(true);
  try {
    const box = await alice.waitForSelector(composerSelector,{timeout});
    await box.type(offlineMarker);
    const [committed] = await Promise.all([encryptedSend(alice),box.press('Enter')]);
    assert.equal(committed.status(),200);
    assert.ok(!(await bob.evaluate(text=>document.body.innerText.includes(text),offlineMarker)));
  } finally { await bob.setOfflineMode(false); }
  await displays(bob,offlineMarker);
  console.log('PASS: Element caught up and decrypted a message sent while its connection was offline');
  const restartId = randomUUID();
  const pending = `${profiles}/restart-${restartId}`;
  await writeFile(pending,restartId,{flag:'wx',mode:0o600});
  await rename(pending,`${profiles}/restart-request`);
  let restarted = false;
  for (let attempt=0;attempt<60;attempt++) {
    if ((await readFile(`${profiles}/restart-complete`,'utf8'))===restartId) { restarted = true; break; }
    await sleep(250);
  }
  assert.ok(restarted,'Local homeserver did not restart');
  const afterRestart = `Element message after homeserver restart ${randomUUID()}`;
  const restartBox = await alice.waitForSelector(composerSelector,{timeout});
  await restartBox.type(afterRestart);
  const [sentAfterRestart] = await Promise.all([encryptedSend(alice),restartBox.press('Enter')]);
  assert.equal(sentAfterRestart.status(),200);
  await displays(bob,afterRestart);
  await displays(bob,marker);
  console.log('PASS: open Element sessions resumed encrypted chat after the homeserver process restarted');
  await alice.bringToFront();
  const typingRequest = alice.waitForResponse(response=>response.request().method()==='PUT'
    && new URL(response.url()).pathname.includes('/typing/') && JSON.parse(response.request().postData()??'{}').typing===true,{timeout});
  typingRequest.catch(()=>{});
  const finalBox = await alice.waitForSelector(composerSelector,{timeout});
  const finalMarker = `Element typing and receipts ${randomUUID()}`;
  await finalBox.type(finalMarker);
  assert.equal((await typingRequest).status(),200);
  await bob.waitForSelector('.mx_WhoIsTypingTile_label',{timeout,visible:true});
  const reads = [];
  const onResponse = response=>{
    const path = new URL(response.url()).pathname;
    if (path.includes('/receipt/') || path.endsWith('/read_markers')) reads.push(response);
  };
  bob.on('response',onResponse);
  try {
    const [wire] = await Promise.all([encryptedSend(alice),finalBox.press('Enter')]);
    assert.equal(wire.status(),200);
    const {event_id:eventId} = await wire.json();
    await bob.bringToFront();
    await displays(bob,finalMarker);
    const deadline = Date.now()+timeout;
    const acknowledged = () => reads.some(response=>response.ok() && (
      ['m.read','m.read.private'].some(kind=>decodeURIComponent(new URL(response.url()).pathname).endsWith(`/${kind}/${eventId}`))
      || Object.values(JSON.parse(response.request().postData()??'{}')).includes(eventId)));
    while (!acknowledged() && Date.now()<deadline) await sleep(100);
    assert.ok(acknowledged(),'Element did not acknowledge the new event with a read receipt');
    await bob.waitForSelector('.mx_WhoIsTypingTile_label',{timeout,hidden:true});
  } finally { bob.off('response',onResponse); }
  console.log('PASS: stock Element displays and clears typing and submits a read receipt for the new message');
  attachmentDir = await mkdtemp(resolve('artifacts/element-dm-file-'));
  const filename = `dm-${randomUUID().slice(0,8)}.txt`;
  const original = `Element DM attachment ${randomUUID()}!!!\n`;
  assert.equal(Buffer.byteLength(original),62);
  const file = `${attachmentDir}/${filename}`;
  await writeFile(file,original,{mode:0o600});
  const input = await alice.$('input[type=file][multiple]');
  assert.ok(input,'Element attachment input was missing');
  await input.uploadFile(file);
  const submit = await alice.waitForSelector('button.mx_Dialog_primary',{timeout,visible:true});
  const [upload,fileEvent] = await Promise.all([waitResponse(alice,'/upload','POST'),encryptedSend(alice),submit.click()]);
  assert.equal(upload.status(),200);
  assert.equal(fileEvent.status(),200);
  const attachment = await byText(bob,'.mx_MFileBody_info',filename.replace('.','\\.'));
  const downloaded = bob.waitForResponse(response=>response.request().method()==='GET' && new URL(response.url()).pathname.includes('/download/'),{timeout});
  const [download] = await Promise.all([downloaded,attachment.click()]);
  assert.equal(download.status(),200);
  await bob.waitForFunction(text=>globalThis.__dmAttachmentCleartext===text,{timeout},original);
  console.log('PASS: Element shared and decrypted a byte-exact encrypted attachment in the managed DM');
  await alice.bringToFront();
  const target = (await alice.waitForFunction(text=>[...document.querySelectorAll('.mx_EventTile')].find(e=>e.innerText.includes(text)),{timeout},finalMarker)).asElement();
  assert.ok(target);
  await target.hover();
  const options = await target.waitForSelector('.mx_MessageActionBar [title="Options"], .mx_MessageActionBar [aria-label="Options"]',{timeout,visible:true});
  await options.click();
  await (await byText(alice,'[role="menuitem"],button','^Remove$')).click();
  const [removed] = await Promise.all([alice.waitForResponse(r=>new URL(r.url()).pathname.includes('/redact/')&&r.request().method()==='PUT',{timeout}),
    byText(alice,'[role="dialog"] button,[role="dialog"] [role="button"]','^Remove$').then(button=>button.click())]);
  assert.equal(removed.status(),200,'Element redaction request');
  for (const page of [bob,alice]) {
    await page.waitForFunction(text=>![...document.querySelectorAll('.mx_EventTile')].some(e=>e.innerText.includes(text)),{timeout},finalMarker);
    await displays(page,'Message deleted');
  }
  await bob.reload({waitUntil:'domcontentloaded'});
  await displays(bob,'Message deleted');
  assert.ok(!(await bob.evaluate(text=>document.body.innerText.includes(text),finalMarker)));
  console.log('PASS: stock Element removed an encrypted message from both timelines and it remained redacted after reload');
  const messageTile = async (page,text=marker) => (await page.waitForFunction(text=>[...document.querySelectorAll('.mx_EventTile')]
    .find(element=>element.innerText.includes(text)),{timeout},text)).asElement();
  await bob.bringToFront();
  const bobTile = await messageTile(bob);
  await bobTile.hover();
  const react = await bobTile.waitForSelector('.mx_MessageActionBar [title="React"], .mx_MessageActionBar [aria-label="React"]',{timeout,visible:true});
  await react.click();
  const [sentReaction] = await Promise.all([
    bob.waitForResponse(r=>new URL(r.url()).pathname.includes('/send/m.reaction/')&&r.request().method()==='PUT',{timeout}),
    byText(bob,'[role="menuitem"],button,[role="button"]','^(Thumbs up|👍\\uFE0F?)$').then(button=>button.click()),
  ]);
  assert.equal(sentReaction.status(),200);
  const {event_id:reactionId} = await sentReaction.json();
  const aliceTile = await messageTile(alice);
  const aliceReaction = await aliceTile.waitForSelector('.mx_ReactionsRowButton',{timeout});
  assert.match(await aliceReaction.evaluate(button=>button.textContent),/👍/u);
  const ownReaction = await bobTile.waitForSelector('.mx_ReactionsRowButton',{timeout});
  const [unreacted] = await Promise.all([bob.waitForResponse(r=>decodeURIComponent(new URL(r.url()).pathname).includes(`/redact/${reactionId}/`)
      && r.request().method()==='PUT',{timeout}),ownReaction.click()]);
  assert.equal(unreacted.status(),200);
  await aliceTile.waitForSelector('.mx_ReactionsRowButton',{timeout,hidden:true});
  console.log('PASS: stock Element showed an emoji reaction in both clients and removed it when toggled off');
  await alice.bringToFront();
  const originalTile = await messageTile(alice,afterRestart);
  await originalTile.hover();
  const editButton = await originalTile.waitForSelector('.mx_MessageActionBar [title="Edit"], .mx_MessageActionBar [aria-label="Edit"]',{timeout,visible:true});
  await editButton.click();
  const editor = await alice.waitForSelector('.mx_EditMessageComposer [contenteditable="true"]',{timeout,visible:true});
  const replacement = `Edited encrypted message ${randomUUID()}`;
  await editor.click();
  await alice.keyboard.down('Control');
  try { await alice.keyboard.press('a'); } finally { await alice.keyboard.up('Control'); }
  await editor.type(replacement);
  const [edit] = await Promise.all([encryptedSend(alice),byText(alice,'.mx_EditMessageComposer button,.mx_EditMessageComposer [role="button"]','^Save$').then(button=>button.click())]);
  assert.equal(edit.status(),200);
  const wireEdit = JSON.parse(edit.request().postData());
  assert.equal(wireEdit['m.relates_to'].rel_type,'m.replace');
  assert.equal(wireEdit.algorithm,'m.megolm.v1.aes-sha2');
  assert.ok(!JSON.stringify(wireEdit).includes(replacement));
  await displays(bob,replacement);
  assert.ok(!(await bob.evaluate(text=>document.body.innerText.includes(text),afterRestart)));
  await bob.reload({waitUntil:'domcontentloaded'});
  await displays(bob,replacement);
  console.log('PASS: stock Element encrypted an edit and showed the replacement on the recipient before and after reload');
  const openThread = async page => {
    await page.bringToFront();
    const tile = await messageTile(page,replacement);
    await tile.hover();
    const button = await tile.waitForSelector('[title="Reply in thread"], [aria-label="Reply in thread"]',{timeout,visible:true});
    await button.click();
    return page.waitForSelector('.mx_ThreadView',{timeout,visible:true});
  };
  const thread = await openThread(bob);
  const threadBox = await thread.waitForSelector('[contenteditable="true"]',{timeout,visible:true});
  const threadText = `Encrypted Element thread reply ${randomUUID()}`;
  await threadBox.type(threadText);
  const [threadReply] = await Promise.all([encryptedSend(bob),threadBox.press('Enter')]);
  assert.equal(threadReply.status(),200);
  const wireThread = JSON.parse(threadReply.request().postData());
  assert.ok(['m.thread','io.element.thread'].includes(wireThread['m.relates_to'].rel_type));
  assert.ok(!JSON.stringify(wireThread).includes(threadText));
  await openThread(alice);
  await alice.waitForFunction(text=>document.querySelector('.mx_ThreadView')?.innerText.includes(text),{timeout},threadText);
  console.log('PASS: stock Element opened a thread and decrypted the other user’s encrypted thread reply');
} catch (error) {
  for (const ctx of contexts) for (const page of await ctx.pages()) {
    console.error(await page.evaluate(()=>({body:document.body.innerText.slice(-1200),controls:[...document.querySelectorAll('button,[role="button"],input')].slice(-45).map(e=>e.getAttribute('aria-label')||e.getAttribute('placeholder')||e.textContent.trim()).filter(Boolean)})).catch(()=>undefined));
  }
  throw error;
} finally {
  for (const ctx of contexts) await ctx.close();
  if (attachmentDir) await rm(attachmentDir,{recursive:true,force:true});
  browser.disconnect();
}
