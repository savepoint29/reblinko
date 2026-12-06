// Actual Vditor modes + real browser HTTP/Blob lifecycle; deterministic loopback
// server supplies the bytes. Native permission and MinIO tests run separately.
const assert=require('node:assert/strict'),http=require('node:http'),fs=require('node:fs'),path=require('node:path');
const {chromium}=require('../web/node_modules/playwright'),esbuild=require('../web/node_modules/esbuild');
const png=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6nS8AAAAASUVORK5CYII=','base64');
(async()=>{
 const bundle=await esbuild.build({entryPoints:['web/src/upstream-api/editor-resources.ts'],bundle:true,write:false,format:'iife',globalName:'EditorResources',platform:'browser'});
 let authorized=0;const received=[];
 const server=http.createServer((q,r)=>{
  if(q.url==='/'){r.setHeader('content-type','text/html');r.end('<div id="editor"></div>');return;}
  if(q.url.startsWith('/api/v2/resources/resolve?')){const catalog=new URL(q.url,'http://localhost').searchParams.get('path');received.push(catalog);if(q.headers.authorization!=='Bearer editor-fixture'){r.writeHead(401);r.end();return;}r.setHeader('content-type','application/json');r.end(JSON.stringify({id:17,path:catalog}));return;}
  if(q.url==='/api/v2/resources/17/content'){if(q.headers.authorization!=='Bearer editor-fixture'){r.writeHead(401);r.end();return;}authorized++;r.setHeader('content-type','image/png');r.end(png);return;}
  if(q.url.startsWith('/vendor/vditor/dist/')){const file=path.resolve('web/node_modules/vditor/dist',q.url.slice('/vendor/vditor/dist/'.length));try{r.end(fs.readFileSync(file));}catch{r.writeHead(404);r.end();}return;}
  r.writeHead(404);r.end();
 });await new Promise(r=>server.listen(0,'127.0.0.1',r));
 const browser=await chromium.launch({executablePath:process.env.BLINKO_CHROMIUM_PATH||'/usr/bin/chromium',headless:true,args:['--no-sandbox']});
 try{const page=await browser.newPage();await page.goto('http://127.0.0.1:'+server.address().port+'/');await page.addScriptTag({url:'/vendor/vditor/dist/index.min.js'});await page.addScriptTag({content:bundle.outputFiles[0].text});if(process.env.BLINKO_TEST_BASELINE==='1')await page.evaluate(()=>window.EDITOR_RESOURCE_BASELINE=true);
 for(const mode of ['ir','wysiwyg','sv']){
  const result=await page.evaluate(async(mode)=>{
   localStorage.setItem('blinkoToken',JSON.stringify({token:'editor-fixture'}));
   const path='/api/storage/r2/中文%20#空 格.png';const text=`before\n![private](<${path}>)\n![absolute](<${location.origin}${path}>)\n![stable](/api/v2/resources/17/content)\n\n[document](<${path}>)\n`;
   document.getElementById('editor').innerHTML='';let editor;await new Promise(resolve=>{editor=new Vditor('editor',{cdn:'/vendor/vditor',mode,cache:{enable:false},value:text,preview:{delay:10},after:resolve});});
   editor.setValue(text);
   editor.setValue(text);
   const root=document.getElementById('editor');
   // Baseline flag deliberately omits the new adapter for RED reproduction.
   const release=window.EDITOR_RESOURCE_BASELINE?()=>{}:EditorResources.attachEditorResources(root,()=>editor.getValue());
   let image;for(let i=0;i<100;i++){image=Array.from(root.querySelectorAll('img')).find(e=>e.style.content.includes('blob:'));if(image)break;await new Promise(r=>setTimeout(r,20));}
   const before=editor.getValue();const content=image?.style.content||'';const blob=content.match(/blob:[^"')]+/)?.[0];const bytes=blob?Array.from(new Uint8Array(await(await fetch(blob)).arrayBuffer())):[];
   const external=document.createElement('img');external.src='https://external.invalid/a.png';root.querySelector('.vditor-preview')?.append(external);
   await new Promise(r=>setTimeout(r,25));const externalStyle=external.style.content;external.remove();
   release();let revoked=false;if(blob)try{await fetch(blob);}catch{revoked=true;}
   const after=editor.getValue();const sources=Array.from(root.querySelectorAll('img')).map(e=>e.getAttribute('src'));editor.destroy();return{before,after,bytes,content,revoked,externalStyle,sources};
  },mode);
  if(!result.content.includes('blob:'))console.log(JSON.stringify({mode,result,received}));
  assert.ok(result.content.includes('blob:'),mode+' private editor preview is authenticated');
  assert.deepEqual(result.bytes,Array.from(png));assert.equal(result.before,result.after);assert.ok(result.after.includes('/api/storage/r2/中文%20#空 格.png'));assert.ok(!result.after.includes('blob:'));assert.equal(result.revoked,true);assert.equal(result.externalStyle,'');console.log(mode+' editor authenticated bytes/source preservation/cleanup passed');
 }
 assert.equal(authorized,3);assert.ok(received.every(v=>v==='/api/storage/r2/中文%20#空 格.png'));
 }finally{await browser.close();await new Promise(r=>server.close(r));}
})().catch(e=>{console.error(e);process.exitCode=1;});
