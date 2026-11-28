import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdirSync,mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {test} from 'node:test';

const origin='https://fixture.cloudfront.net';
const room='!example:fixture.cloudfront.net';
const saved={origin,room,managed:true,receiver:'fixture-token',cursor:'classic-before',slidingCursor:'slide-before',eventId:'$test',marker:'ciphertext'};

function mockFetch({room,receiver,eventId,marker},fault) {
  const event={event_id:eventId,content:{ciphertext:marker}};
  globalThis.fetch=async (url,opts)=>{
    if(opts.headers.authorization!==`Bearer ${receiver}`) throw Error('Wrong session');
    const {pathname,searchParams}=new URL(url);
    let body;
    if(pathname.endsWith('/whoami')) body={user_id:'@delta:fixture.cloudfront.net'};
    else if(pathname.endsWith('/messages')) body={chunk:[event]};
    else if(pathname.endsWith('/org.matrix.simplified_msc3575/sync')) {
      const pos=searchParams.get('pos');
      if(opts.method!=='POST' || !JSON.parse(opts.body).room_subscriptions[room]) throw Error('Missing room subscription');
      if(pos==='slide-before') body={pos:'slide-after',rooms:{[room]:{timeline:fault==='duplicate'?[event,event]:[event]}}};
      else if(pos==='slide-after') body={pos,rooms:fault==='replay'?{[room]:{timeline:[event]}}:{}};
      else throw Error('Wrong Sliding Sync position');
    } else if(pathname.endsWith('/sync')) {
      const since=searchParams.get('since');
      if(!['classic-before','classic-after'].includes(since)) throw Error('Wrong classic cursor');
      body={next_batch:'classic-after',rooms:{join:since==='classic-before'?{[room]:{timeline:{events:[event]}}}:{}}};
    } else throw Error('Unexpected request');
    return Response.json(body);
  };
}

test('continuity verifies both cursors and rejects duplicate or replayed events',()=>{
  mkdirSync('artifacts',{recursive:true});
  const dir=mkdtempSync('artifacts/continuity-test-');
  try {
    writeFileSync(join(dir,'forward-leg.json'),JSON.stringify(saved),{mode:0o600});
    const run=fault=>{
      const code=`(${mockFetch.toString()})(${JSON.stringify(saved)},${JSON.stringify(fault)})`;
      return spawnSync(process.execPath,['--import',`data:text/javascript,${encodeURIComponent(code)}`,
        'scripts/dm-revision-continuity.mjs','after',origin,dir,'--managed','forward-leg'],{encoding:'utf8',timeout:10000});
    };
    const pass=run('none');
    assert.equal(pass.status,0,pass.stderr);
    assert.match(pass.stdout,/classic and Sliding Sync cursors/);
    assert.match(run('duplicate').stderr,/2 !== 1/);
    assert.match(run('replay').stderr,/must not replay/);
  } finally {rmSync(dir,{recursive:true,force:true});}
});
