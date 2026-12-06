const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm'),ts=require('../web/node_modules/typescript');
const exported={},poolExport={};const compile=file=>ts.transpileModule(fs.readFileSync(file,'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText;
let token='owner-a',context,reads=0;const pending=[];const revoked=[];const window=new EventTarget();
const urls={createObjectURL:()=>`blob:${reads}`,revokeObjectURL:u=>revoked.push(u)};
vm.runInNewContext(compile('web/src/upstream-api/media-pool.ts'),{exports:poolExport,AbortController,DOMException,URL:urls});
let resolveGrant;const mocks={
 './client':{currentToken:()=>token,nativeClient:()=>{throw Error('stable ID must not list catalog');}},
 './shares':{publicShareContext:()=>context,publicAttachmentId:()=>7},
 './resources':{resourceCatalogPath:p=>p,resourceBlob:(path,{signal})=>{reads++;return new Promise((resolve,reject)=>{pending.push(resolve);signal.addEventListener('abort',()=>reject(new DOMException('abort','AbortError')),{once:true});});}},
 './resource-resolver':{resolveResource:p=>({kind:'internal',path:p})},'./media-pool':poolExport
};
vm.runInNewContext(compile('web/src/upstream-api/media.ts'),{exports:exported,require:n=>mocks[n],window,Event,AbortController,DOMException,URLSearchParams,fetch:(url)=>url.startsWith('/api/v2/resources/resolve?')?Promise.resolve({ok:true,json:async()=>({id:7})}):new Promise(resolve=>{resolveGrant=()=>resolve({ok:true,json:async()=>({url:'/api/v2/media/opaque'})});})});
(async()=>{
 const first=exported.acquireImage('/api/v2/resources/7/content');const canceled=assert.rejects(first.promise,{name:'AbortError'});await Promise.resolve();token='owner-b';window.dispatchEvent(new Event('blinko-token-changed'));await canceled;first.release();
 const next=exported.acquireImage('/api/v2/resources/7/content');await Promise.resolve();pending.at(-1)({});assert.equal(await next.promise,'blob:2');
 const alias=exported.acquireImage('/api/file/historical.png');assert.equal(await alias.promise,'blob:2');assert.equal(reads,2,'stable and historical paths must share one attachment read');alias.release();
 context={share_key:'share-a',ticket:'ticket-a'};window.dispatchEvent(new Event('blinko-share-changed'));assert.deepEqual(revoked,['blob:2']);next.release();
 const playback=exported.mediaPlaybackUrl('/api/v2/resources/7/content');const stale=assert.rejects(playback,/Session changed/);context={share_key:'share-b',ticket:'ticket-b'};window.dispatchEvent(new Event('blinko-share-changed'));resolveGrant();await stale;
 console.log('Media lifecycle: account switch aborts, new scope refetches, historical+stable ID dedupe, share switch revokes, stale playback grant is rejected');
})().catch(e=>{console.error(e);process.exit(1)});
