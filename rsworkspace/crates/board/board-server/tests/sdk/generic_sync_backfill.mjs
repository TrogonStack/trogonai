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
const {SyncProvider}=await import(pathToFileURL(resolve('@vercel/board/sync')));
const {trogonBoard}=await import(pathToFileURL(createRequire(join(hosting, 'package.json')).resolve('@trogonai/board-hosting')));
const sent=[];
const seen=[];
class Provider extends SyncProvider {
 constructor(){super({platform:'backfill-provider',canStartThreads:true},async sync=>{
  if(sync.direction!=='out')return;
  seen.push({type:sync.event.type,target:sync.target});
  if(sync.event.type==='thread.synced')await sync.deliver();
 });}
 async resolveTarget(target){return {target,channel:target,kind:'channel'};}
 async post(target,kind,body){
  sent.push({target,kind,markdown:body.markdown});
  return {thread:kind==='channel'?'external-thread':target,message:`external-${sent.length}`};
 }
}
const {team,backend}=trogonBoard({url:'http://generic-backfill.fixture.invalid/api/board',basePath:'/api/board',gateway:{url:settings.url,credentialFor:()=>null,selfCredential:()=>settings.token,trust:{grants:async()=>[]}},sync:{[settings.key]:new Provider()}});
async function drain(){
 for(let pass=0;pass<20;pass++)if(await backend.runWatchers()===0)return;
 assert.fail('native watcher queues did not become idle');
}
await drain();
const root=await team.post(settings.channel,{text:'Backfill native root',noSync:false});
await team.reply(root.id,{text:'Prior native reply',noSync:false});
await team.reply(root.id,{text:'Private noSync reply',noSync:true});
await drain();
assert.equal(sent.length,0);
const attached=await team.sync(root.id,`${settings.key}:room`);
assert.equal(attached.attached,true);
await drain();
assert.equal(sent.length,2,`a target attachment must backfill its existing root and eligible reply: ${JSON.stringify(seen)}`);
assert.equal(sent[0].kind,'channel');
assert.ok(sent[0].markdown.includes('Backfill native root'));
assert.equal(sent[1].kind,'thread');
assert.ok(sent[1].markdown.includes('Prior native reply'));
assert.ok(sent.every(post=>!post.markdown.includes('Private noSync reply')));
const silent=await team.post(settings.channel,{text:'Private noSync root',noSync:true});
await team.reply(silent.id,{text:'Reply to private root',noSync:false});
await drain();
const beforeSilent=sent.length;
await team.sync(silent.id,`${settings.key}:silent-room`);
await drain();
assert.equal(sent.length,beforeSilent,'a noSync root must not deliver when a target is attached');
const remaining=await team.matches({wait:0});
assert.deepEqual(remaining,[]);
const backfillEvents=seen.filter(event=>event.type==='thread.synced'&&event.target===`${settings.key}:room`).length;
process.stdout.write(JSON.stringify(z.object({delivered:z.literal(2),backfillEvents:z.literal(1),silentDelivered:z.literal(0),remaining:z.literal(0)}).parse({delivered:sent.length,backfillEvents,silentDelivered:sent.length-beforeSilent,remaining:remaining.length})));
