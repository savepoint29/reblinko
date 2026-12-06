/** Catalog strings and encoded transport URLs are different representations.
 * Never guess by repeatedly decoding a catalog key (literal %20 is valid).
 */
export type ResourceReference =
 | {kind:'internal';path:string;attachmentId?:number}
 | {kind:'external'|'temporary';url:string}
 | {kind:'unsupported'};
export function resolveResource(value:string,origin=location.origin,representation:'catalog'|'uri'='catalog'):ResourceReference {
 if(value.startsWith('blob:')||value.startsWith('data:'))return {kind:'temporary',url:value};
 let path=value;
 if(/^https?:\/\//i.test(value)){
  let url:URL;try{url=new URL(value);}catch{return {kind:'unsupported'};}
  if(url.username||url.password)return {kind:'unsupported'};
  if(url.origin!==origin)return {kind:'external',url:value};
  path=value.replace(/^https?:\/\/[^/]+/i,'')||'/';
 }
 if(representation==='uri'){
  try{path=decodeURIComponent(new URL(path,origin).pathname);}catch{return {kind:'unsupported'};}
 }
 if(/[?&](?:token|ticket|x-amz-[^=]*)=/i.test(path))return {kind:'unsupported'};
 const stable=path.match(/^\/api\/v2\/resources\/([1-9][0-9]*)\/content$/);
 if(stable){const id=Number(stable[1]);return Number.isSafeInteger(id)?{kind:'internal',path,attachmentId:id}:{kind:'unsupported'};}
 if(!/^\/api\/(?:file|s3file)\/.+/.test(path)&&!/^\/api\/storage\/[A-Za-z0-9_-]+\/.+/.test(path))return {kind:'unsupported'};
 const key=path.replace(/^\/api\/(?:file|s3file)\/|^\/api\/storage\/[A-Za-z0-9_-]+\//,'');
 if(key.split('/').some(p=>p==='.'||p==='..'||!p)||/[\u0000-\u001f\\]/.test(key))return {kind:'unsupported'};
 return {kind:'internal',path};
}

export function stableAttachmentReference(id:number):string {
 if(!Number.isSafeInteger(id)||id<=0)throw new Error('Invalid attachment identity');
 return `/api/v2/resources/${id}/content`;
}
/** Standard Markdown syntax, with a storage-independent ID for new references. */
export function attachmentMarkdown(id:number,name:string,isImage:boolean):string {
 const label=name.replace(/[\\[\]]/g,'\\$&').replace(/[\r\n]/g,' ');
 return `${isImage?'!':''}[${label}](${stableAttachmentReference(id)})`;
}
