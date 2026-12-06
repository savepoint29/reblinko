const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
const ts=require('../web/node_modules/typescript');
const source=ts.transpileModule(fs.readFileSync('web/src/upstream-api/resources.ts','utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText;
let shared=false,requested,downloaded,deleted;
let path;const facade={};
const resolver={};vm.runInNewContext(ts.transpileModule(fs.readFileSync('web/src/upstream-api/resource-resolver.ts','utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS}}).outputText,{exports:resolver,URL,location:{origin:'http://localhost'}});
vm.runInNewContext(source,{exports:facade,URL,URLSearchParams,Blob,Response,fetch:async(url,init)=>{if(url.startsWith('/api/v2/public-shares/')){requested=7;return new Response(new Blob(['public']));}requested=new URL(url,'http://localhost').searchParams.get('path');return new Response(new Blob(['private']));},setTimeout:f=>f(),location:{origin:'http://localhost'},document:{createElement:()=>({click(){downloaded=this.download;}})},require:p=>p==='./resource-resolver'?resolver:p==='./shares'?{publicShareContext:()=>shared?{}:undefined,publicAttachmentId:p=>p===path?7:undefined,publicResourceBlob:async id=>{requested=id;return new Blob(['public'])}}:{currentToken:()=>undefined,nativeClient:()=>({getResourceContentByPath:async i=>{requested=i.path;return new Blob(['private'])},listResourceBrowser:async q=>{if(q.folder==='')return [{id:11,path:'/api/file/example.png'}];assert.equal(q.folder,'uploads');assert.equal(q.size,100);return q.page===1?Array.from({length:100},(_,n)=>({id:n+20,path:'/api/file/uploads/other-'+n})): [{id:8,path}]},deleteResource:async id=>{deleted=id}})}});
const markdown={};
vm.runInNewContext(ts.transpileModule(fs.readFileSync('web/src/upstream-api/catalog-markdown.ts','utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS}}).outputText,{exports:markdown,require:()=>facade});
(async()=>{
 for(const prefix of ['/api/file/','/api/s3file/','/api/storage/p10/']){
 path=prefix+'uploads/中文%20#文件.png';shared=false;
 const image={type:'image',url:path};markdown.preserveCatalogImagePaths()({type:'root',children:[image]});assert.equal(image.data.hProperties['data-catalog-path'],path);
 for(const type of ['link','definition']){const link={type,url:path};markdown.preserveCatalogImagePaths()({type:'root',children:[link]});assert.equal(link.data?.hProperties?.['data-catalog-path'],path);}
 const external={type:'image',url:'https://foreign.invalid/image.png'};markdown.preserveCatalogImagePaths()({type:'root',children:[external]});assert.equal(external.data,undefined);
 await facade.resourceBlob(path);assert.equal(requested,path);
 await facade.resourceBlob('http://localhost'+path);assert.equal(requested,path);
 shared=true;await facade.resourceBlob(path);assert.equal(requested,7);
 await assert.rejects(facade.resourceBlob('https://foreign.invalid'+path));
 await facade.downloadResource(path);assert.equal(downloaded,'中文%20#文件.png');
 shared=false;await facade.downloadResource('/api/file/uploads/字面%文件.png');assert.equal(downloaded,'字面%文件.png');
 await facade.deleteResourceByPath(path);assert.equal(deleted,8);
 await facade.deleteResourceByPath(path,99);assert.equal(deleted,99);
 await facade.deleteResourceByPath('/api/file/example.png');assert.equal(deleted,11);
 }
 console.log('Catalog Unicode/%/# byte and filename preservation, foreign denial, exact-path paginated parent-folder deletion passed');
})().catch(e=>{console.error(e);process.exitCode=1});
