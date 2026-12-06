import {RenewableMedia} from './renewable-media';
import {currentToken} from './client';
import {publicShareContext,publicAttachmentId} from './shares';
import {resourceBlob,resourceCatalogPath} from './resources';
import {resolveResource} from './resource-resolver';
import {MediaPool} from './media-pool';
export function mediaScope(){return JSON.stringify([currentToken(),publicShareContext()]);}
let scope=mediaScope();const pool=new MediaPool((path,signal)=>resourceBlob(path,{signal}));
type Identity={refs:number;controller:AbortController;promise:Promise<number>;ready:boolean};
const identities=new Map<string,Identity>();let resolving=0;const identityQueue:Array<()=>void>=[];
function drainIdentities(){while(resolving<4&&identityQueue.length){resolving++;identityQueue.shift()!();}}
export function resetMedia(){pool.clear();for(const entry of identities.values())entry.controller.abort();identities.clear();scope=mediaScope();if(typeof window!=='undefined')window.dispatchEvent(new Event('blinko-media-scope-changed'));}
function imageIdentity(path:string){
 let entry=identities.get(path);
 if(!entry){
  const controller=new AbortController();const expected=mediaScope();
  const created:Identity={refs:0,controller,promise:Promise.resolve(0),ready:false};
  created.promise=new Promise<void>(resolve=>{identityQueue.push(resolve);drainIdentities();}).then(async()=>{
   try{
    if(controller.signal.aborted||expected!==mediaScope())throw new DOMException('Released','AbortError');
    const token=currentToken();const response=await fetch('/api/v2/resources/resolve?'+new URLSearchParams({path}),{headers:token?{Authorization:'Bearer '+token}:{},signal:controller.signal,cache:'no-store'});
    if(!response.ok)throw new Error(`图片加载失败（${response.status}）`);
    const metadata=await response.json() as {id:number};if(!Number.isSafeInteger(metadata.id)||metadata.id<=0)throw new Error('Invalid attachment identity');
    created.ready=true;return metadata.id;
   }catch(error){if(identities.get(path)===created)identities.delete(path);throw error;}
   finally{resolving--;drainIdentities();}
  });
  entry=created;identities.set(path,entry);
 }
 entry.refs++;const current=entry;let released=false;
 return {promise:entry.promise,release:()=>{if(released)return;released=true;if(--current.refs===0&&!current.ready){current.controller.abort();if(identities.get(path)===current)identities.delete(path);}}};
}
export function acquireImage(path:string){
 if(scope!==mediaScope())resetMedia();const resolved=resolveResource(path);
 if(resolved.kind==='temporary'||resolved.kind==='external')return {promise:Promise.resolve(resolved.url),release:()=>{}};
 const stable=path.match(/^\/api\/v2\/resources\/([1-9]\d*)\/content$/)?.[1];
 const context=publicShareContext();const publicId=context?publicAttachmentId(path):undefined;
 if(context&&!publicId&&!stable)return {promise:Promise.reject(new Error('资源不属于当前分享')),release:()=>{}};
 if(stable||publicId)return pool.acquire(`/api/v2/resources/${publicId||stable}/content`);
 const catalog=resourceCatalogPath(path);if(!catalog)return {promise:Promise.reject(new Error('Unsupported resource')),release:()=>{}};
 const identity=imageIdentity(catalog);const expected=mediaScope();let released=false;let lease:ReturnType<MediaPool['acquire']>|undefined;
 const promise=identity.promise.then(id=>{if(released||expected!==mediaScope())throw new DOMException('Released','AbortError');lease=pool.acquire(`/api/v2/resources/${id}/content`);return lease.promise;});
 return {promise,release:()=>{if(released)return;released=true;identity.release();lease?.release();}};
}
/** HTML media receives only a five minute opaque grant, never a bearer token. */
export async function mediaPlaybackUrl(path:string,signal?:AbortSignal):Promise<string>{
 const resolved=resolveResource(path);if(resolved.kind==='temporary'||resolved.kind==='external')return resolved.url;
 const expectedScope=mediaScope();const context=publicShareContext();let id=path.match(/^\/api\/v2\/resources\/(\d+)\/content$/)?.[1];
 if(context)id=String(publicAttachmentId(path)||id||'');
 const catalog=!id?resourceCatalogPath(path):undefined;
 if(!id&&!catalog)throw new Error('Unsupported resource');
 if(expectedScope!==mediaScope())throw new Error('Session changed');
 const token=currentToken();const response=await fetch(id?`/api/v2/resources/${id}/media-grants`:'/api/v2/resources/media-grants',{method:'POST',headers:{'content-type':'application/json',...(token?{Authorization:`Bearer ${token}`}:{})},body:JSON.stringify({path:catalog,public_share_access:context}),signal,cache:'no-store'});
 if(!response.ok)throw new Error(`媒体加载失败（${response.status}）`);const grant=await response.json() as {url:string};if(expectedScope!==mediaScope())throw new Error('Session changed');return grant.url;
}
if(typeof window!=='undefined'){window.addEventListener('storage',resetMedia);window.addEventListener('blinko-token-changed',resetMedia);window.addEventListener('blinko-share-changed',resetMedia);}

export function renewableMedia(element:HTMLMediaElement,path:string,callbacks:ConstructorParameters<typeof RenewableMedia>[2]={}){
 const controller=new RenewableMedia(element,signal=>mediaPlaybackUrl(path,signal),callbacks);
 const stop=()=>controller.dispose();window.addEventListener('blinko-media-scope-changed',stop);
 return {start:()=>controller.start(),resume:()=>controller.resume(),dispose:()=>{window.removeEventListener('blinko-media-scope-changed',stop);controller.dispose();}};
}
