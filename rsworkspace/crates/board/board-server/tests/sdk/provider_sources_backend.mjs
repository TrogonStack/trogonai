import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const [hosting, packageDirectory] = process.argv.slice(1);
const resolve = createRequire(join(hosting, 'package.json')).resolve;
const { z } = await import(pathToFileURL(resolve('zod')));
const configuration = z.object({
  BOARD_PROVIDER_TEST_URL: z.string().url(),
  BOARD_PROVIDER_TEST_MUTATE: z.string().url(),
  BOARD_PROVIDER_TEST_NATIVE_USER: z.string().min(1),
}).parse(process.env);
const credentials = z.object({
  BOARD_PROVIDER_TEST_MANAGER: z.string().min(1),
  BOARD_PROVIDER_TEST_CONNECTOR: z.string().min(1),
}).safeParse(process.env);
if (!credentials.success) throw new Error('The provider fixture credentials are required');
const stock = createRequire(join(packageDirectory, 'package.json')).resolve;
assert.equal(JSON.parse(readFileSync(stock('@vercel/board/package.json'), 'utf8')).version, '0.57.0');
const { SyncProvider, envelope } = await import(pathToFileURL(stock('@vercel/board/sync')));
const { trogonBoard } = await import(pathToFileURL(createRequire(join(hosting, 'package.json')).resolve('@trogonai/board-hosting')));

const key = 'provider-source';
const app = 'http://provider-board.fixture.invalid/api/board';
const permalink = 'https://chat.example.test/archives/C0123ABC/p1730000000000001';

class Provider extends SyncProvider {
  reads = [];
  joins = [];
  typed = [];
  links = [];
  constructor() { super({ platform: 'slack' }, async () => undefined); }
  async receive() { throw new Error('No provider webhook in this fixture'); }
  async resolveChannel(channel) { return channel; }
  async resolveTarget() { throw new Error('No provider target resolution in this fixture'); }
  async post() { throw new Error('No provider delivery in this fixture'); }
  event({ id, key, event, raw }) { return envelope(this.platform, key, event, raw, id); }
  locate(url) {
    if (url === permalink) return { thread: 'C0123ABC:1730000000.000001', message: '1730000000.000001' };
    if (url === permalink.replace('000001','000002')) return { thread: 'C0123ABC:1730000000.000001', message: '1730000000.000002' };
    return null;
  }
  async startTyping(thread, latest, status) { this.typed.push({thread,latest,status}); }
  async url(thread,message) { this.links.push({thread,message}); return message==='1730000000.000002'?permalink.replace('000001','000002'):permalink; }
  async read(target, { limit, after }) {
    this.reads.push({ target, limit, after });
    return { channel: 'C0123ABC', name: 'support', thread: null, messages: [], more: false, next: null };
  }
  async join(target) {
    this.joins.push(target);
    return { channel: 'C0123ABC', name: 'support', joined: true };
  }
}

const provider = new Provider();
let delegated = false;
const mounted = trogonBoard({
  url: app,
  basePath: '/api/board',
  authenticate: () => ({ id: 'vercel:user:provider-manager', kind: 'person', handle: 'manager' }),
  sync: { [key]: provider },
  gateway: {
    url: configuration.BOARD_PROVIDER_TEST_URL,
    credentialFor: () => credentials.data.BOARD_PROVIDER_TEST_MANAGER + (delegated ? '.delegated' : ''),
    selfCredential: () => credentials.data.BOARD_PROVIDER_TEST_CONNECTOR,
    trust: { grants: async () => [{ id: 'people', principals: [{ kind: 'all-users' }], can: { '*': ['manage'] } }] },
  },
});

const read = (target) => mounted.GET(new Request(`${app}/sources/${key}/read?target=${encodeURIComponent(target)}&limit=7`));
assert.equal((await read('C0123ABC')).status, 200);
assert.deepEqual(provider.reads, [{ target: 'C0123ABC', limit: 7, after: null }]);
assert.equal((await mounted.POST(new Request(`${app}/sources/${key}/join`, {
  method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ target: '#support' }),
}))).status, 200);
assert.deepEqual(provider.joins, ['#support']);
assert.equal((await read(permalink)).status, 200);
assert.equal(provider.reads.at(-1).target, permalink);
assert.equal((await read('COTHER')).status, 403);
assert.equal(provider.reads.length, 2);


async function connectorRequest(path,body) {
  const response=await fetch(configuration.BOARD_PROVIDER_TEST_URL+path,{method:'POST',headers:{authorization:`Bearer ${credentials.data.BOARD_PROVIDER_TEST_CONNECTOR}`,'content-type':'application/json'},body:JSON.stringify(body)});
  assert.equal(response.status,path==='/messages'?201:200);
  return z.record(z.string(),z.json()).parse(await response.json());
}
async function mutate(body) {
  const response=await fetch(configuration.BOARD_PROVIDER_TEST_MUTATE,{method:'POST',headers:{authorization:`Bearer ${credentials.data.BOARD_PROVIDER_TEST_MANAGER}`,'content-type':'application/json'},body:JSON.stringify(body)});
  assert.equal(response.status,200);
}
const posted=z.object({message:z.object({id:z.string()})});
const root=posted.parse(await connectorRequest('/messages',{channel:'support/provider',text:'Mounted native helper root',noSync:true})).message.id;
const reply=posted.parse(await connectorRequest('/messages',{re:root,text:'Mounted native helper reply',noSync:true})).message.id;
const external=`${key}:C0123ABC:1730000000.000001`;
await connectorRequest('/sync/receipts',{kind:'thread',message:root,target:`${key}:C0123ABC`,targetKind:'channel',cause:'request'});
for(const[id,message]of[[root,'1730000000.000001'],[reply,'1730000000.000002']])await connectorRequest('/sync/receipts',{kind:'message',message:id,target:`${key}:C0123ABC`,external:{thread:external,message}});
const synced=(id,scope)=>mounted.GET(new Request(`${app}/messages/${id}/sync`,{headers:scope?{'x-board-can':scope}:{}}));
const linked=(url)=>mounted.GET(new Request(`${app}/links?url=${encodeURIComponent(url)}`));
const typing=(id,scope)=>mounted.POST(new Request(`${app}/messages/${id}/typing`,{method:'POST',headers:{'content-type':'application/json',...(scope?{'x-board-can':scope}:{})},body:JSON.stringify({status:'Reviewing'})}));
const syncedView=z.object({targets:z.array(z.object({target:z.string(),key:z.string(),thread:z.string().nullable(),message:z.string().nullable(),url:z.string().nullable(),undelivered:z.string().nullable()}))});
for(const[id,message,url]of[[root,'1730000000.000001',permalink],[reply,'1730000000.000002',permalink.replace('000001','000002')]]) {
  const response=await synced(id,'support/provider=read');assert.equal(response.status,200);
  assert.deepEqual(syncedView.parse(await response.json()).targets,[{target:`${key}:C0123ABC`,key,thread:external,message,url,undelivered:null}]);
  const resolved=await linked(url);assert.equal(resolved.status,200);assert.equal(posted.parse(await resolved.json()).message.id,root);
}
assert.equal((await linked('https://unknown.example.test/unmapped')).status,404);
assert.equal((await typing(root)).status,403);
assert.equal(provider.typed.length,0);
await mutate({grant:{id:'provider-helper-manager-post',pattern:'support/provider',grantee:{person:configuration.BOARD_PROVIDER_TEST_NATIVE_USER},permissions:['PERMISSION_READ','PERMISSION_POST','PERMISSION_MANAGE']}});
assert.equal((await typing(root,'support/provider=read')).status,403);assert.equal(provider.typed.length,0);
const typed=await typing(root);assert.equal(typed.status,200);assert.deepEqual(await typed.json(),{targets:[external]});
assert.deepEqual(provider.typed,[{thread:'C0123ABC:1730000000.000001',latest:null,status:'Reviewing'}]);
const threadView=z.object({message:z.object({id:z.string(),deleted:z.boolean(),text:z.string()}),replies:z.array(z.object({id:z.string(),deleted:z.boolean()}))});
await connectorRequest(`/messages/${reply}/delete`,{});
let retained=await linked(permalink.replace('000001','000002'));assert.equal(retained.status,200);
assert.equal(threadView.parse(await retained.json()).replies.find(({id})=>id===reply)?.deleted,true);
await connectorRequest(`/messages/${root}/delete`,{});
for(const[id,url]of[[root,permalink],[reply,permalink.replace('000001','000002')]]) {
  const response=await synced(id);assert.equal(response.status,200);assert.equal(syncedView.parse(await response.json()).targets.length,1);
  const found=await linked(url);assert.equal(found.status,200);const view=threadView.parse(await found.json());assert.equal(view.message.deleted,true);assert.equal(view.message.text,'');
  assert.equal((await typing(id)).status,404);
}
assert.equal(provider.typed.length,1);

delegated = true;
assert.equal((await read('C0123ABC')).status, 403);
assert.equal(provider.reads.length, 2);
delegated = false;
const revoked = await fetch(configuration.BOARD_PROVIDER_TEST_MUTATE, {
  method: 'POST',
  headers: { authorization: `Bearer ${credentials.data.BOARD_PROVIDER_TEST_MANAGER}`, 'content-type': 'application/json' },
  body: JSON.stringify({ setConnectorSync: { channel: 'support/provider', workloadId: 'machine', key, enabled: false } }),
});
assert.equal(revoked.status, 200);
assert.equal((await read('C0123ABC')).status, 403);
assert.equal(provider.reads.length, 2);

const linkCount=provider.links.length;
const finalStatus=await synced(root);assert.equal(finalStatus.status,200);assert.deepEqual(await finalStatus.json(),{targets:[]});
assert.equal((await linked(permalink)).status,404);
assert.equal(provider.links.length,linkCount);assert.equal(provider.typed.length,1);
