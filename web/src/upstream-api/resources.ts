import {publicShareContext,publicAttachmentId} from './shares';
import {nativeClient,currentToken} from './client';
import {resolveResource} from './resource-resolver';
export {resolveResource} from './resource-resolver';
/** Exact catalog paths retain literal Unicode, percent and fragment characters. */
export function resourceCatalogPath(path:string):string|undefined {
 const resolved=resolveResource(path);return resolved.kind==='internal'?resolved.path:undefined;
}
export type DownloadProgress={loaded:number;total?:number};
export type ResourceReadOptions={signal?:AbortSignal;onProgress?:(progress:DownloadProgress)=>void};
async function resourceResponse(path:string,signal?:AbortSignal):Promise<Response>{
 const reference=resolveResource(path);
 const catalogPath=reference.kind==='internal'?reference.path:undefined;
 if(!catalogPath)throw new Error('Unsupported resource path');
 const context=publicShareContext();
 let url:string,init:RequestInit;
 if(context){
  const id=publicAttachmentId(catalogPath);if(!id)throw new Error('资源不属于当前分享');
  url='/api/v2/public-shares/resources/'+id+'/content';
  init={method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(context),signal};
 }else{
  url=reference.kind==='internal'&&reference.attachmentId?reference.path:'/api/v2/resources/content?'+new URLSearchParams({path:catalogPath});
  const token=currentToken();init={headers:token?{Authorization:'Bearer '+token}:{},signal,cache:'no-cache'};
 }
 const response=await fetch(url,init);
 if(!response.ok)throw new Error('附件读取失败（'+response.status+'）');
 return response;
}
/** Blob URLs are presentation-only; callers own and release generated URLs. */
export async function resourceBlob(path:string,options:ResourceReadOptions={}):Promise<Blob>{return (await resourceResponse(path,options.signal)).blob();}
export async function resourceObjectUrl(path:string):Promise<string>{
 const resolved=resolveResource(path);
 if(resolved.kind==='external'||resolved.kind==='temporary')return resolved.url;
 return URL.createObjectURL(await resourceBlob(path));
}
const FALLBACK_MAX_BYTES=256*1024*1024;
type FileSink={write:(chunk:Uint8Array)=>Promise<void>;close:()=>Promise<void>;abort:()=>Promise<void>};
type SavePicker=(options:{suggestedName:string})=>Promise<{createWritable:()=>Promise<FileSink>}>;
export async function downloadResource(path:string,name?:string,options:ResourceReadOptions={}){
 const resolved=resolveResource(path);
 if(resolved.kind==='unsupported')throw new Error('Unsupported resource path');
 let filename=(name||path.split('/').pop()||'attachment').replace(/[\/\\\u0000-\u001f]/g,'_');
 if(resolved.kind!=='internal'){
  const a=document.createElement('a');a.href=resolved.url;a.download=filename;a.rel='noopener noreferrer';a.click();return;
 }
 // Open the picker during the click gesture, before slow network work expires
 // browser activation. The user can choose the name; fallback uses server metadata.
 const picker=(globalThis as typeof globalThis & {showSaveFilePicker?:SavePicker}).showSaveFilePicker;
 let sink:FileSink|undefined;
 let response:Response|undefined;
 try{
  if(picker){const handle=await picker.call(globalThis,{suggestedName:filename});sink=await handle.createWritable();}
  response=await resourceResponse(resolved.path,options.signal);
  if(!name&&!sink){const encoded=response.headers.get('content-disposition')?.match(/filename\*=UTF-8''([^;]+)/i)?.[1];
   if(encoded)try{filename=decodeURIComponent(encoded).replace(/[\/\\\u0000-\u001f]/g,'_');}catch{/* keep safe fallback */}
  }
  const length=Number(response.headers.get('content-length'));
  const total=Number.isFinite(length)&&length>0?length:undefined;
  if(!sink&&total&&total>FALLBACK_MAX_BYTES){await response.body?.cancel();throw new Error('此浏览器的大文件下载需要支持保存到文件的浏览器（如 Chrome/Edge），或使用较小文件');}
  const reader=response.body?.getReader();if(!reader)throw new Error('浏览器不支持流式下载');
  const chunks:Uint8Array<ArrayBuffer>[]=[];let loaded=0;
  try{
   while(true){const {value,done}=await reader.read();if(done)break;loaded+=value.byteLength;
    if(sink)await sink.write(value);
    else{if(loaded>FALLBACK_MAX_BYTES)throw new Error('文件超过此浏览器的内存下载上限，请使用支持保存到文件的 Chrome/Edge');chunks.push(new Uint8Array(value));}
    options.onProgress?.({loaded,total});
   }
  }catch(error){await reader.cancel().catch(()=>{});throw error;}
  if(sink){await sink.close();sink=undefined;return;}
  const url=URL.createObjectURL(new Blob(chunks,{type:response.headers.get('content-type')||'application/octet-stream'}));
  try{const a=document.createElement('a');a.href=url;a.download=filename;a.click();}
  finally{setTimeout(()=>URL.revokeObjectURL(url),1000);}
 }catch(error){await sink?.abort().catch(()=>{});if(response?.body&&!response.body.locked)await response.body.cancel().catch(()=>{});throw error;}
}

/** Resolve catalog metadata in its actual parent folder, then use owner-checked deletion. */
export async function deleteResourceByPath(path:string,id?:number){
 const catalogPath=resourceCatalogPath(path);
 if(!catalogPath)throw new Error('Unsupported resource path');
 if(id){await nativeClient().deleteResource(id);return;}
 const reference=resolveResource(path);if(reference.kind==='internal'&&reference.attachmentId){await nativeClient().deleteResource(reference.attachmentId);return;}
 const key=catalogPath.replace(/^\/api\/(?:file|s3file)\/|^\/api\/storage\/[A-Za-z0-9_-]+\//,'');const separator=key.lastIndexOf('/');const folder=separator<0?'':key.slice(0,separator);
 for(let page=1;;page++){
  const items=await nativeClient().listResourceBrowser({folder,page,size:100});
  const resource=items.find(r=>r.path===catalogPath && r.id!=null);
  if(resource?.id){await nativeClient().deleteResource(resource.id);return;}
  if(items.length<100)throw new Error('Attachment not found');
 }
}
