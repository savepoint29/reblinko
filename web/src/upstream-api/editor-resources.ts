import {acquireImage} from './media';
import {unified} from 'unified';
import remarkParse from 'remark-parse';
import {resourceCatalogPath,downloadResource} from './resources';
type AstNode={type:string;url?:string;identifier?:string;position?:{start:{offset?:number};end:{offset?:number}};children?:AstNode[]};
/** CSS display replacement leaves Vditor's src/markers/Markdown untouched.
 * Blob URLs never enter the editable source or the editor's serialization.
 */
export function attachEditorResources(root:HTMLElement,source:()=>string,onError?:(message:string)=>void):()=>void {
 let disposed=false,queued=false;
 const paths=new Map<string,{url?:string;pending:boolean;release:()=>void}>();
 const originals=new Map<HTMLImageElement,string>();
 const links=new WeakMap<Element,string>();
 const renderedUri=(path:string)=>encodeURI(path).replace(/%25/g,'%');
 const scan=()=>{
  queued=false;if(disposed)return;
  const known=new Map<string,string|undefined>();
  const markdown=source();
  const imageSources:{raw:string;path:string}[]=[];
  const references:AstNode[]=[],definitions=new Map<string,string>();
  const stack:AstNode[]=[unified().use(remarkParse).parse(markdown) as AstNode];
  while(stack.length){const node=stack.pop()!;
   if(node.type==='definition'&&node.identifier&&node.url)definitions.set(node.identifier.toLowerCase(),node.url);
   if(node.type==='imageReference')references.push(node);
   if(node.url&&['image','link','definition'].includes(node.type)){
    const path=resourceCatalogPath(node.url);
    if(path&&node.type==='image'&&node.position?.start.offset!==undefined&&node.position.end.offset!==undefined)imageSources.push({raw:markdown.slice(node.position.start.offset,node.position.end.offset),path});
    if(path)for(const key of [path,renderedUri(path),location.origin+path,renderedUri(location.origin+path),node.url,renderedUri(node.url)]){if(known.has(key)&&known.get(key)!==path)known.set(key,undefined);else known.set(key,path);}
   }
   if(node.children)stack.push(...node.children);
  }
  for(const node of references){
   const url=node.identifier?definitions.get(node.identifier.toLowerCase()):undefined;
   const path=url?resourceCatalogPath(url):undefined;
   if(path&&node.position?.start.offset!==undefined&&node.position.end.offset!==undefined)imageSources.push({raw:markdown.slice(node.position.start.offset,node.position.end.offset),path});
  }
  // Lute's split preview may leave a CommonMark angle destination containing
  // whitespace as literal text. Repair only an AST-recognized image token in
  // the read-only preview; never touch the editable source/markers or code.
  const preview=root.querySelector('.vditor-preview .vditor-reset');
  if(preview)for(const image of imageSources){
   const walker=document.createTreeWalker(preview,NodeFilter.SHOW_TEXT);let text:Node|null;
   while((text=walker.nextNode())){
    const at=text.textContent?.indexOf(image.raw)??-1;
    if(at<0||text.parentElement?.closest('code,pre'))continue;
    const img=document.createElement('img');img.src=image.path;
    const value=text.textContent||'';const fragment=document.createDocumentFragment();fragment.append(document.createTextNode(value.slice(0,at)),img,document.createTextNode(value.slice(at+image.raw.length)));text.parentNode?.replaceChild(fragment,text);
    break;
   }
  }
  const used=new Set<string>();
  for(const image of root.querySelectorAll<HTMLImageElement>('img[src]')){
   const path=known.get(image.getAttribute('src')||'');
   if(!path){const prior=originals.get(image);if(prior!==undefined){image.style.content=prior;originals.delete(image);}continue;}
   used.add(path);
   if(!originals.has(image))originals.set(image,image.style.content);
   let entry=paths.get(path);
   if(!entry){
    const lease=acquireImage(path);entry={pending:true,release:lease.release};paths.set(path,entry);
    const loading=entry;
    void lease.promise.then(url=>{
     if(disposed||paths.get(path)!==loading)return;
     loading.url=url;loading.pending=false;schedule();
    }).catch(error=>{loading.pending=false;if(!disposed&&paths.get(path)===loading)onError?.(error instanceof Error?error.message:'图片加载失败');});
   }
   image.style.content=entry.url?`url("${entry.url}")`:originals.get(image)||'';
  }
  for(const anchor of root.querySelectorAll<HTMLAnchorElement>('a[href]')){
   const path=known.get(anchor.getAttribute('href')||'');if(path)links.set(anchor,path);else links.delete(anchor);
  }
  // Keep only objects still displayed; cancellation never cancels another editor.
  for(const [path,entry]of paths)if(!used.has(path)){entry.release();paths.delete(path);}
  for(const [image,original]of originals)if(!root.contains(image)){image.style.content=original;originals.delete(image);}
 };
 const schedule=()=>{if(!queued&&!disposed){queued=true;queueMicrotask(scan);}};
 const click=(event:MouseEvent)=>{
  const anchor=event.target instanceof Element?event.target.closest('a'):null;
  const path=anchor?links.get(anchor):undefined;if(!path)return;
  event.preventDefault();event.stopPropagation();void downloadResource(path).catch(error=>{if(!(error instanceof DOMException&&error.name==='AbortError'))onError?.(error instanceof Error?error.message:'下载失败');});
 };
 const observer=new MutationObserver(schedule);
 observer.observe(root,{childList:true,subtree:true,attributes:true,attributeFilter:['src','href']});
 const reset=()=>{for(const entry of paths.values())entry.release();paths.clear();for(const [image,original]of originals)image.style.content=original;schedule();};
 window.addEventListener('blinko-media-scope-changed',reset);
 root.addEventListener('click',click,true);schedule();
 return ()=>{disposed=true;observer.disconnect();root.removeEventListener('click',click,true);window.removeEventListener('blinko-media-scope-changed',reset);
  for(const entry of paths.values()){entry.release();}paths.clear();
  for(const [image,original]of originals)image.style.content=original;originals.clear();
 };
}
