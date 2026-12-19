import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
const resolve=createRequire(join(process.argv[2],'package.json')).resolve;
const {z}=await import(pathToFileURL(resolve('zod')));
const settings=z.object({package:z.string(),url:z.string().url(),channel:z.string().min(1),mutate:z.string().url(),principal:z.literal('vercel:project:prj_mountedconformance:production'),hosting:z.string()}).parse(Object.fromEntries(['package','url','channel','mutate','principal','hosting'].map((key,index)=>[key,process.argv[index+2]])));
const credentials=z.object({BOARD_TOKEN:z.string().min(1),BOARD_MANAGER_TOKEN:z.string().min(1)}).safeParse(process.env);
if(!credentials.success)throw new Error('Fixture credential variables are required');
assert.equal(JSON.parse(readFileSync(resolve('@vercel/board/package.json'),'utf8')).version,'0.57.0');
const {board}=await import(pathToFileURL(resolve('@vercel/board')));
const {conformance}=await import(pathToFileURL(resolve('@vercel/board/conformance')));
const {SyncProvider}=await import(pathToFileURL(resolve('@vercel/board/sync')));
const {o:http,u:connect}=await import(pathToFileURL(join(settings.package,'dist/server-BSexF7Bk.mjs')));
const {trogonBoard}=await import(pathToFileURL(createRequire(join(settings.hosting, 'package.json')).resolve('@trogonai/board-hosting')));
const check=z.object({group:z.string(),name:z.string(),status:z.enum(['passed','failed','skipped']),detail:z.string().optional()}).passthrough();
const reportSchema=z.object({url:z.string(),checks:z.array(check),ok:z.boolean()}).passthrough();
const identitySchema=z.object({principal:z.string(),actor:z.string(),kind:z.string()}).passthrough();
const app='http://mounted-conformance.fixture.invalid/api/board';
const bindings=[];
let marker;
let identity;
let located=0;
let linkedURLs=0;
class Provider extends SyncProvider {
 constructor(){super({platform:'conformance'},async()=>{});}
 locate(value){const url=new URL(value);if(url.hostname!=='provider.fixture.invalid')return null;located+=1;return {thread:url.searchParams.get('thread'),message:url.searchParams.get('message')};}
 async url(thread,message){linkedURLs+=1;return 'https://provider.fixture.invalid/link?'+new URLSearchParams({thread,message});}
}
const {team}=trogonBoard({url:app,basePath:'/api/board',authenticate:({credential})=>credential===credentials.data.BOARD_TOKEN?{id:settings.principal,kind:'deployment',handle:'mounted-fixture'}:null,
 gateway:{url:settings.url,credentialFor:()=>credentials.data.BOARD_TOKEN,selfCredential:()=>credentials.data.BOARD_TOKEN,
  trust:{grants:async()=>[{id:'mounted-role-cap',principals:[{kind:'project',projectId:'prj_mountedconformance',environments:['production']}],can:{'*':'all'}}]}},
 sync:{conformance:new Provider()}});
async function bindRun(){
 assert.equal(identity.principal,settings.principal);assert.ok(marker&&/^[0-9a-f]{8}$/.test(marker));
 const external=`conformance:${marker}`;
 if(bindings.some(binding=>binding.external===external))return;
 const response=await fetch(settings.mutate,{method:'POST',headers:{authorization:`Bearer ${credentials.data.BOARD_MANAGER_TOKEN}`,'content-type':'application/json'},body:JSON.stringify({setConnectorSource:{bind:{channel:settings.channel,workloadId:'machine',key:'conformance',externalChannel:external}}})});
 assert.ok(response.ok,`fixture source binding failed: ${response.status}`);
 bindings.push({channel:settings.channel,workload:'machine',key:'conformance',external,receipt:z.record(z.string(),z.json()).parse(await response.json())});
}
function withHeaders(extra={}){
 const transport=connect(app,{token:credentials.data.BOARD_TOKEN,async fetch(input,init){
  const request=new Request(input,init);for(const[name,value]of Object.entries(extra))request.headers.set(name,value);
  if(request.headers.has('authorization'))assert.ok(request.headers.get('authorization')===`Bearer ${credentials.data.BOARD_TOKEN}`,'the fixture keeps one workload credential for every request');
  const path=new URL(request.url).pathname;
  const body=request.method==='POST'?await request.clone().json().catch(()=>null):null;
  const response=await team.fetch(request);
  if(response.ok&&request.method==='POST'&&path.endsWith('/messages')&&body?.channel===settings.channel){
   const candidate=body.labels?.conformance;if(typeof candidate==='string'&&/^[0-9a-f]{8}$/.test(candidate)){assert.ok(marker===undefined||marker===candidate);marker=candidate;}
  }
  if(response.ok&&request.method==='POST'&&path.endsWith('/watchers')&&body?.sync?.some(entry=>entry.key==='conformance'&&entry.platform==='conformance')){
   const registration=await response.clone().json();assert.equal(registration.owner,settings.principal);await bindRun();
  }
  return response;
 }});
 return board({backend:http(app,{fetch:transport.fetch})});
}
const client=withHeaders();
identity=identitySchema.parse(await client.me());assert.equal(identity.principal,settings.principal);assert.equal(identity.actor,settings.principal);assert.equal(identity.kind,'deployment');
const report=reportSchema.parse(await conformance(client,{channel:settings.channel,withHeaders}));
const mountedChecks={knownLink:false,unknownLink:false,retainedLink:false,providerURLs:false,outsideChannelDenied:false};
let mountedFailure=null;
try {
 await client.register({watch:{},sync:[{key:'conformance',platform:'conformance'}]});
 const external=`conformance:${marker}:mounted-known`;
 const author={id:'conformance:user:mounted-known',handle:'mounted-known',name:'Mounted author',avatar:null,isBot:false};
 const imported=await client.syncImport({op:'post',channel:settings.channel,from:'conformance',text:'Known provider link',noSync:true,id:`mounted-known-${marker}`,author,origin:{channel:`conformance:${marker}`,thread:external,message:'known',subthread:null,context:null}});
 const link='https://provider.fixture.invalid/link?'+new URLSearchParams({thread:`${marker}:mounted-known`,message:'known'});
 const found=await client.linked(link);assert.equal(found.message.id,imported.message);mountedChecks.knownLink=true;
 await assert.rejects(client.linked('https://provider.fixture.invalid/link?thread=absent&message=unknown'),error=>error.status===404&&error.code==='message_not_found');mountedChecks.unknownLink=true;
 const synced=await client.sync(imported.message);assert.ok(synced.targets.some(target=>typeof target.url==='string'&&target.url.includes('provider.fixture.invalid')));mountedChecks.providerURLs=linkedURLs>0&&located>0;
 await client.syncImport({op:'delete',from:'conformance',author,origin:{thread:external,message:'known'}});
 const retained=await client.linked(link);assert.equal(retained.message.deleted,true);mountedChecks.retainedLink=true;
 await assert.rejects(client.post('outside-mounted',{text:'not allowed'}),error=>error.status===403);mountedChecks.outsideChannelDenied=true;
}catch(error){mountedFailure={status:typeof error.status==='number'?error.status:null,code:typeof error.code==='string'?error.code:null,message:String(error.message)};}
process.stdout.write(JSON.stringify(z.object({identity:identitySchema,bindings:z.array(z.record(z.string(),z.json())),report:reportSchema,mountedChecks:z.object({knownLink:z.boolean(),unknownLink:z.boolean(),retainedLink:z.boolean(),providerURLs:z.boolean(),outsideChannelDenied:z.boolean()}),mountedFailure:z.object({status:z.number().nullable(),code:z.string().nullable(),message:z.string()}).nullable()}).parse({identity,bindings,report,mountedChecks,mountedFailure})));
process.exitCode=report.ok&&Object.values(mountedChecks).every(Boolean)?0:1;
