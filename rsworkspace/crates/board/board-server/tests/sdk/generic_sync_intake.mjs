import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
const [hosting,packageDirectory,url,channel,key]=process.argv.slice(2);
const resolve=createRequire(join(packageDirectory,'package.json')).resolve;
const {z}=await import(pathToFileURL(resolve('zod')));
const settings=z.object({url:z.string().url(),channel:z.string().min(1),key:z.string().min(1),token:z.string().min(1)}).parse({url,channel,key,token:process.env.BOARD_GENERIC_SYNC_TOKEN});
assert.equal(JSON.parse(readFileSync(resolve('@vercel/board/package.json'),'utf8')).version,'0.57.0');
const {SyncProvider,envelope}=await import(pathToFileURL(resolve('@vercel/board/sync')));
const {trogonBoard}=await import(pathToFileURL(createRequire(join(hosting, 'package.json')).resolve('@trogonai/board-hosting')));
class Provider extends SyncProvider {
 constructor(fn){super({platform:'another-provider'},fn);}
 async receive(){throw new Error('no live webhook');}
 async resolveChannel(channel){return channel;}
 event({id,key,event,raw}){return envelope(this.platform,key,event,raw,id);}
}
let callbacks=0;
let root;
let detached;
let release;
const gate=new Promise(resolve=>{release=resolve;});
const app='http://generic-sync.fixture.invalid/api/board';
const {team,backend}=trogonBoard({url:app,basePath:'/api/board',gateway:{url:settings.url,credentialFor:()=>null,selfCredential:()=>settings.token,trust:{grants:async()=>[]}},sync:{[settings.key]:new Provider(async sync=>{
 if(sync.direction!=='in')return;
 callbacks+=1;
 assert.equal(sync.event.kind,'lifecycle');
 assert.deepEqual(sync.event.raw,{marker:'generic-lifecycle'});
 const imported=await sync.import(settings.channel);
 root=z.string().parse(imported.root);
 const callback=await sync.board.post(settings.channel,{text:'Native lifecycle callback',noSync:true});
 assert.ok(callback.id);
 detached=gate.then(()=>sync.board.post(settings.channel,{text:'Detached callback',noSync:true}));
 detached.catch(()=>{});
})}});
await backend.runWatchers();
assert.equal(callbacks,1);
release();
await assert.rejects(detached,error=>error.status===403);
const remaining=await team.inboxNext(settings.key);
assert.deepEqual(remaining,[]);
process.stdout.write(JSON.stringify(z.object({callbacks:z.number(),root:z.string(),detachedDenied:z.literal(true),remaining:z.number()}).parse({callbacks,root,detachedDenied:true,remaining:remaining.length})));
