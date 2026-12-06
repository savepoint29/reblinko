import {test,expect} from '@playwright/test';
import './native-only';
import './cdn-proxy';
const base=process.env.BLINKO_E2E_BASE_URL||'http://127.0.0.1:33010';
const credentials={name:'p95-admin',password:'p95-local-browser-fixture'};
const png=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6nS8AAAAASUVORK5CYII=','base64');
test('P10 upload destination displays its name and hot switches without restart', async ({page, request}) => {
  await page.goto(base+'/signin?lng=zh');
  await page.locator('input[name="用户名"]').fill(credentials.name);
  await page.locator('input[name="password"]').fill(credentials.password);
  await page.getByRole('button',{name:'登录',exact:true}).click();
  await expect(page).toHaveURL(/\/$/);
  await page.goto(base+'/settings?lng=zh');
  await page.getByRole('button',{name:'Storage / S3 / R2',exact:true}).click();
  const destination=page.getByRole('button',{name:/Upload destination/});
  await expect(destination).toContainText('legacy — blinko-p10-contract');
  const auth=await request.post(base+'/api/v2/auth/login',{data:credentials});
  const headers={Authorization:'Bearer '+(await auth.json()).token};
  for (const [label, profile] of [['Local files',null],['legacy — blinko-p10-contract','legacy']] as const) {
    await destination.click();
    const saved=page.waitForResponse(r=>r.url().endsWith('/api/v2/storage/default')&&r.request().method()==='PUT');
    await page.getByRole('option',{name:label,exact:true}).click();
    const response=await saved; expect(response.ok()).toBeTruthy();
    expect(response.request().postDataJSON()).toEqual({default_profile:profile});
    expect((await response.json()).restart_required).toBe(false);
    const uploaded=await request.post(base+'/api/v2/resources?name=hot-switch.png&type=image%2Fpng',{headers:{...headers,'content-type':'application/octet-stream'},data:png});
    expect(uploaded.ok()).toBeTruthy();
    const resource=await uploaded.json();
    expect(resource.path).toMatch(profile===null ? /^\/api\/file\// : /^\/api\/storage\/legacy\//);
    const downloaded=await request.get(base+resource.path,{headers});
    expect(downloaded.ok()).toBeTruthy();
    expect(await downloaded.body()).toEqual(png);
    await expect(destination).toContainText(label);
    await expect.poll(async()=> (await (await request.get(base+'/api/v2/storage/config',{headers})).json()).default_profile).toBe(profile);
  }
  await page.reload();
  await page.getByRole('button',{name:'Storage / S3 / R2',exact:true}).click();
  await expect(destination).toContainText('legacy — blinko-p10-contract');
});
for(const kind of ['native','legacy'] as const){
 test(`P10 ${kind} remote Markdown and shared images preserve literal keys`,async({page,request})=>{
  const auth=await request.post(base+'/api/v2/auth/login',{data:credentials});expect(auth.ok()).toBeTruthy();
  const headers={Authorization:'Bearer '+(await auth.json()).token};
  let image:{id:number,path:string};
  if(kind==='legacy') image=JSON.parse(process.env.BLINKO_E2E_LEGACY_RESOURCE||'null');
  else { const upload=await request.post(base+'/api/v2/resources?name='+encodeURIComponent('中文%20#图.png')+'&type=image%2Fpng',{headers:{...headers,'content-type':'application/octet-stream'},data:png});expect(upload.ok()).toBeTruthy();image=await upload.json(); }
  expect(image).toBeTruthy();expect(image.path).toContain(kind==='legacy'?'/api/s3file/':'/api/storage/legacy/');expect(image.path).toContain('中文%20#图.png');
  const documentBytes=Buffer.from('private-document-'+kind);
  const docUpload=await request.post(base+'/api/v2/resources?name='+encodeURIComponent('中文%20#报告.pdf')+'&type=application%2Fpdf',{headers:{...headers,'content-type':'application/octet-stream'},data:documentBytes});expect(docUpload.ok()).toBeTruthy();const document=await docUpload.json();
  const marker=`P10 ${kind} browser ${Date.now()}`;
  const content=`${marker}\n![远程图片](${image.path})\n\n[下载文档][doc]\n\n[doc]: <${document.path}>`;

  const created=await request.post(base+'/api/v2/notes',{headers,data:{content,note_type:0,attachment_paths:[image.path,document.path]}});expect(created.ok()).toBeTruthy();const note=await created.json();
  const rename=await request.put(base+`/api/v2/resources/${image.id}/name`,{headers,data:{name:`重命名-${kind}%20#图片.png`}});expect(rename.ok()).toBeTruthy();
  expect((await request.get(base+image.path.replace(/#/g,'%23').replace(/%(?!23)/g,'%25'))).status()).toBe(401);
  await page.goto(base+'/signin?lng=zh');await page.locator('input[name="用户名"]').fill(credentials.name);await page.locator('input[name="password"]').fill(credentials.password);await page.getByRole('button',{name:'登录',exact:true}).click();await expect(page).toHaveURL(/\/$/);
  await page.goto(base+'/detail?id='+note.id+'&lng=zh');
  const card=page.locator(`[data-note-id="${note.id}"]`);await expect(card).toBeVisible();
  const markdown=card.locator('.markdown-image-wrapper img[src^="blob:"]').first();await expect(markdown).toBeVisible();
  const readImage=async()=>markdown.evaluate(async e=>Array.from(new Uint8Array(await (await fetch((e as HTMLImageElement).src)).arrayBuffer())));
  expect(await readImage()).toEqual(Array.from(png));
  // Exercise the real application's editor adapter, not only the card renderer.
  for(const mode of ['ir','wysiwyg','sv','raw']){
    await page.evaluate(mode=>localStorage.setItem('blinko-editor-view-mode',mode),mode);
    await page.reload();await card.getByText(marker,{exact:true}).dblclick();
    const editor=page.locator('#vditor-edit');await expect(editor).toBeVisible();
    if(mode!=='raw')await expect.poll(async()=>editor.locator('img').evaluateAll(images=>images.some(image=>(image as HTMLImageElement).style.content.includes('blob:')))).toBe(true);
    else await expect(editor.locator('.vditor-sv')).toContainText(image.path);
    await page.getByRole('button',{name:'保存笔记',exact:true}).click();
    await expect.poll(async()=>((await (await request.get(base+`/api/v2/notes/${note.id}`,{headers})).json()).content)).not.toContain('blob:');
    const saved=await (await request.get(base+`/api/v2/notes/${note.id}`,{headers})).json();expect(saved.content).toContain(image.path);
  }
  // Force the bounded Blob fallback for browser download automation; disk stream
  // and memory cap are separately covered by the transport contract test.
  await page.evaluate(()=>{(window as any).showSaveFilePicker=undefined});
  const privateDownload=page.waitForEvent('download',{timeout:10000});await card.getByRole('link',{name:'下载文档',exact:true}).click();const downloaded=await privateDownload;
  expect(downloaded.suggestedFilename()).toBe(document.name);expect(await (await import('node:fs/promises')).readFile((await downloaded.path())!)).toEqual(documentBytes);
  const shared=await request.post(base+`/api/v2/notes/${note.id}/share`,{headers,data:{password:'123456'}});expect(shared.ok()).toBeTruthy();const key=(await shared.json()).share_encrypted_url;
  await page.context().clearCookies();await page.evaluate(()=>{localStorage.clear();sessionStorage.clear()});
  await page.goto(base+'/share/'+key+'?lng=zh');await expect(page.getByRole('button',{name:'验证',exact:true})).toBeVisible();
  await page.goto(base+'/share/'+key+'?lng=zh&password=123456');
  const publicImage=page.locator('.markdown-image-wrapper img[src^="blob:"]').first();await expect(publicImage).toBeVisible();
  expect(await publicImage.evaluate(async e=>Array.from(new Uint8Array(await (await fetch((e as HTMLImageElement).src)).arrayBuffer())))).toEqual(Array.from(png));
  await page.evaluate(()=>{(window as any).showSaveFilePicker=undefined});
  const shareDownload=page.waitForEvent('download');await page.getByRole('link',{name:'下载文档',exact:true}).click();const publicDocument=await shareDownload;
  expect(publicDocument.suggestedFilename()).toBe(document.name);expect(await (await import('node:fs/promises')).readFile((await publicDocument.path())!)).toEqual(documentBytes);
  await request.post(base+`/api/v2/notes/${note.id}/share`,{headers,data:{is_cancel:true}});await page.reload();await expect(page.getByText('分享链接不可用',{exact:true})).toBeVisible();
 });
}

async function p1Login(page:any,request:any){
 const response=await request.post(base+'/api/v2/auth/login',{data:credentials});expect(response.ok()).toBeTruthy();
 const headers={Authorization:'Bearer '+(await response.json()).token};
 await page.goto(base+'/signin?lng=zh');await page.locator('input[name="用户名"]').fill(credentials.name);await page.locator('input[name="password"]').fill(credentials.password);await page.getByRole('button',{name:'登录',exact:true}).click();await expect(page).toHaveURL(/\/$/);
 return headers;
}
function p1Wav(){
 const samples=16000*4;const bytes=Buffer.alloc(44+samples*2);
 bytes.write('RIFF');bytes.writeUInt32LE(bytes.length-8,4);bytes.write('WAVEfmt ',8);bytes.writeUInt32LE(16,16);bytes.writeUInt16LE(1,20);bytes.writeUInt16LE(1,22);bytes.writeUInt32LE(16000,24);bytes.writeUInt32LE(32000,28);bytes.writeUInt16LE(2,32);bytes.writeUInt16LE(16,34);bytes.write('data',36);bytes.writeUInt32LE(samples*2,40);
 for(let i=0;i<samples;i++)bytes.writeInt16LE(Math.round(Math.sin(i*2*Math.PI*440/16000)*4000),44+i*2);return bytes;
}
test('P1 editor inserts existing image and file by stable identity and survives rename',async({page,request})=>{
 const headers=await p1Login(page,request);const marker='P1 stable insertion '+Date.now();
 const upload=async(name:string,type:string,data:Buffer)=>{const r=await request.post(base+'/api/v2/resources?'+new URLSearchParams({name,type}),{headers:{...headers,'content-type':'application/octet-stream'},data});expect(r.ok()).toBeTruthy();return r.json();};
 const image=await upload('p1-insert-image.png','image/png',png);const file=await upload('p1-insert-document.txt','text/plain',Buffer.from('P1 document bytes'));
 const created=await request.post(base+'/api/v2/notes',{headers,data:{content:marker,note_type:0,attachment_paths:[image.path,file.path]}});expect(created.ok()).toBeTruthy();const note=await created.json();
 await page.evaluate(()=>localStorage.setItem('blinko-editor-view-mode','ir'));
 await page.goto(base+'/detail?id='+note.id+'&lng=zh');const card=page.locator(`[data-note-id="${note.id}"]`);await expect(card).toBeVisible();await card.getByText(marker,{exact:true}).dblclick();
 const editor=page.locator('#vditor-edit');await expect(editor).toBeVisible();
 for(const resource of [image,file])await page.getByRole('button',{name:'插入到正文 '+resource.name,exact:true}).click({force:true});
 await expect.poll(()=>editor.evaluate(el=>{let parent:any=el;while(parent&&!parent.__storeInstance)parent=parent.parentElement;return parent?.__storeInstance?.vditor?.getValue?.()||el.textContent;})).toContain(`/api/v2/resources/${image.id}/content`);
 await page.getByRole('button',{name:'保存笔记',exact:true}).click();
 await expect.poll(async()=>((await (await request.get(base+`/api/v2/notes/${note.id}`,{headers})).json()).content)).toContain(`/api/v2/resources/${image.id}/content`);
 const saved=await (await request.get(base+`/api/v2/notes/${note.id}`,{headers})).json();
 for(const resource of [image,file]){expect(saved.content).toContain(`/api/v2/resources/${resource.id}/content`);expect(saved.content).not.toContain(resource.path);const renamed=await request.put(base+`/api/v2/resources/${resource.id}/name`,{headers,data:{name:'renamed-'+resource.name}});expect(renamed.ok()).toBeTruthy();}
 expect(saved.content).not.toContain('blob:');
 await page.reload();await expect(card.locator('.markdown-image-wrapper img[src^="blob:"]').first()).toBeVisible();
 const rendered=card.locator('.markdown-image-wrapper img[src^="blob:"]').first();expect(await rendered.evaluate(async e=>Array.from(new Uint8Array(await (await fetch((e as HTMLImageElement).src)).arrayBuffer())))).toEqual(Array.from(png));
 await page.evaluate(()=>{(window as any).showSaveFilePicker=undefined});const pending=page.waitForEvent('download');await card.getByRole('link',{name:file.name,exact:true}).click();const downloaded=await pending;expect(await (await import('node:fs/promises')).readFile((await downloaded.path())!)).toEqual(Buffer.from('P1 document bytes'));
 await page.goto(base+'/resources?lng=zh');const panel=page.getByRole('region',{name:'Storage management'});await expect(panel).toBeVisible();await panel.getByRole('button',{name:'Generate read-only report',exact:true}).click();await expect(panel.getByText('No objects are deleted.',{exact:false})).toBeVisible();await expect(panel.locator('tbody tr').filter({has:page.locator('td',{hasText:String(image.id)})}).first()).toBeVisible();
});

test('P1 real audio and video defer grants until play and stream opaque Range URLs',async({page,request})=>{
 const headers=await p1Login(page,request);
 // Record a real browser-supported video, rather than accepting invalid fixture bytes.
 const videoBytes=Buffer.from(await page.evaluate(async()=>{
  const canvas=document.createElement('canvas');canvas.width=64;canvas.height=64;const context=canvas.getContext('2d')!;const stream=canvas.captureStream(12);const recorder=new MediaRecorder(stream,{mimeType:'video/webm;codecs=vp8'});const chunks:Blob[]=[];
  const done=new Promise<Blob>(resolve=>{recorder.ondataavailable=e=>chunks.push(e.data);recorder.onstop=()=>resolve(new Blob(chunks,{type:'video/webm'}));});recorder.start();let tick=0;const timer=setInterval(()=>{context.fillStyle=tick++%2?'red':'blue';context.fillRect(0,0,64,64)},80);await new Promise(resolve=>setTimeout(resolve,1800));recorder.stop();clearInterval(timer);const blob=await done;stream.getTracks().forEach(track=>track.stop());return Array.from(new Uint8Array(await blob.arrayBuffer()));
 }));
 const wav=p1Wav();const resources=[];
 for(const [name,type,bytes] of [['p1-play.wav','audio/wav',wav],['p1-play.webm','video/webm',videoBytes]] as const){const r=await request.post(base+'/api/v2/resources?'+new URLSearchParams({name,type}),{headers:{...headers,'content-type':'application/octet-stream'},data:bytes});expect(r.ok()).toBeTruthy();resources.push(await r.json());}
 const created=await request.post(base+'/api/v2/notes',{headers,data:{content:'P1 media browser '+Date.now(),note_type:0,attachment_paths:resources.map(r=>r.path)}});expect(created.ok()).toBeTruthy();const note=await created.json();
 await page.addInitScript(()=>{const play=HTMLMediaElement.prototype.play;HTMLMediaElement.prototype.play=function(){(window as any).__p1PlayedMedia=this;return play.call(this);};});
 const grants:string[]=[];const ranges:any[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().includes('/media-grants'))grants.push(r.url());});page.on('response',r=>{if(/\/api\/v2\/media\//.test(r.url()))ranges.push(r);});
 await page.goto(base+'/detail?id='+note.id+'&lng=zh');const card=page.locator(`[data-note-id="${note.id}"]`);await expect(card.getByRole('button',{name:'播放视频',exact:true})).toBeVisible();await expect(card.getByText('p1-play.wav',{exact:true})).toBeVisible();
 expect(grants).toHaveLength(0);expect(ranges).toHaveLength(0);await expect(card.locator('video')).toHaveAttribute('preload','none');expect(await card.locator('video').getAttribute('src')).toBeNull();
 await card.getByRole('button',{name:'播放视频',exact:true}).click();const video=card.locator('video');await expect.poll(()=>video.evaluate(v=>(v as HTMLVideoElement).currentTime)).toBeGreaterThan(0);await expect(video).toHaveAttribute('src',/\/api\/v2\/media\/[a-f0-9]{64}$/);
 await card.getByText('p1-play.wav',{exact:true}).locator('../../..').locator(':scope > div').first().click();await expect.poll(()=>grants.length).toBe(2);await expect.poll(()=>page.evaluate(()=>{const element=(window as any).__p1PlayedMedia as HTMLMediaElement|undefined;return element?.tagName==='AUDIO'?element.currentTime:0;})).toBeGreaterThan(0);await expect.poll(()=>ranges.length).toBeGreaterThanOrEqual(2);
 for(const response of ranges){expect(response.status()).toBe(206);expect(response.request().headers()['range']).toMatch(/^bytes=/);expect(response.headers()['content-range']).toMatch(/^bytes \d+-\d+\/\d+$/);expect(response.headers()['cache-control']).toContain('no-store');expect(response.url()).not.toContain('token=');}
 // A browser fetch validates a precise seek range on the same opaque grant.
 const url=await video.getAttribute('src');const slice=await page.evaluate(async url=>{const r=await fetch(url!,{headers:{Range:'bytes=8-31'}});return {status:r.status,range:r.headers.get('content-range'),bytes:Array.from(new Uint8Array(await r.arrayBuffer()))};},url);
 expect(slice.status).toBe(206);expect(slice.range).toBe(`bytes 8-31/${videoBytes.length}`);expect(slice.bytes).toEqual(Array.from(videoBytes.subarray(8,32)));
});

test('P2 explicit public proxy revalidates share and publication on every Range read',async({page,request})=>{
 const headers=await p1Login(page,request);
 const config=await (await request.get(base+'/api/v2/storage/config',{headers})).json();
 const p=config.profiles.find((p:any)=>p.id==='legacy');
 expect(p).toBeTruthy();
 expect((await request.put(base+'/api/v2/storage/config',{headers,data:{...p,has_credentials:undefined,public_cdn_origin:'https://cdn.example.test',direct_upload_enabled:true}})).ok()).toBeTruthy();
 const uploaded=await request.post(base+'/api/v2/resources?name=p2-public.png&type=image%2Fpng',{headers:{...headers,'content-type':'application/octet-stream'},data:png});expect(uploaded.ok()).toBeTruthy();const resource=await uploaded.json();
 const created=await request.post(base+'/api/v2/notes',{headers,data:{content:`![public](/api/v2/resources/${resource.id}/content)`,note_type:0,attachment_paths:[resource.path]}});expect(created.ok()).toBeTruthy();const note=await created.json();
 const url=base+`/api/v2/public-resources/${resource.id}/content`;
 expect((await request.get(url)).status()).toBe(404);
 expect((await request.post(base+`/api/v2/notes/${note.id}/share`,{headers,data:{password:''}})).ok()).toBeTruthy();
 expect((await request.get(url)).status()).toBe(404);
 const publication=await request.put(base+`/api/v2/resources/${resource.id}/public-delivery`,{headers,data:{enabled:true}});expect(publication.ok()).toBeTruthy();expect((await publication.json()).url).toBe(`https://cdn.example.test/api/v2/public-resources/${resource.id}/content`);
 const served=await request.get(url,{headers:{Range:'bytes=0-7'}});expect(served.status()).toBe(206);expect(await served.body()).toEqual(png.subarray(0,8));expect(served.headers()['cache-control']).toContain('must-revalidate');expect(served.headers()['x-content-type-options']).toBe('nosniff');expect(served.headers()['content-type']).toContain('image/png');
 expect((await request.post(base+`/api/v2/notes/${note.id}/share`,{headers,data:{is_cancel:true}})).ok()).toBeTruthy();expect((await request.get(url)).status()).toBe(404);
 expect((await request.put(base+`/api/v2/resources/${resource.id}/public-delivery`,{headers,data:{enabled:false}})).ok()).toBeTruthy();
 await page.goto(base+'/resources?lng=zh');const panel=page.getByRole('region',{name:'Storage management'});await panel.getByRole('button',{name:'Generate read-only report',exact:true}).click();const row=panel.locator('tbody tr').filter({has:page.locator('td').getByText(String(resource.id),{exact:true})});await row.getByRole('button',{name:'Public delivery',exact:true}).click();await expect(row.getByText('Private delivery (default)',{exact:true})).toBeVisible();
});

test('P2 editor direct upload and confirmed transfer preserve stable references',async({page,request})=>{
 const headers=await p1Login(page,request);
 const config=await (await request.get(base+'/api/v2/storage/config',{headers})).json();const profile=config.profiles.find((p:any)=>p.id==='legacy');
 expect((await request.put(base+'/api/v2/storage/config',{headers,data:{...profile,has_credentials:undefined,direct_upload_enabled:true}})).ok()).toBeTruthy();
 const marker='P2 direct editor '+Date.now();const created=await request.post(base+'/api/v2/notes',{headers,data:{content:marker,note_type:0}});expect(created.ok()).toBeTruthy();const note=await created.json();
 await page.goto(base+'/detail?id='+note.id+'&lng=zh');const card=page.locator(`[data-note-id="${note.id}"]`);await card.getByText(marker,{exact:true}).dblclick();
 const editor=page.locator('[data-editor-mode="edit"]');await expect(editor).toBeVisible();await editor.getByRole('combobox',{name:'上传方式',exact:true}).selectOption('legacy');
 const bucketRequests:any[]=[];page.on('request',r=>{if(r.method()==='PUT'&&r.url().startsWith('http://127.0.0.1:9000/'))bucketRequests.push(r);});
 const completion=page.waitForResponse(r=>r.request().method()==='POST'&&/\/direct-uploads\/[^/]+\/complete$/.test(r.url()));
 await editor.locator('input[type="file"]').first().setInputFiles({name:'p2-browser-direct.png',mimeType:'image/png',buffer:png});
 const completed=await completion;expect(completed.ok()).toBeTruthy();const resource=await completed.json();expect(bucketRequests).toHaveLength(1);expect(bucketRequests[0].headers()['authorization']).toBeUndefined();expect(bucketRequests[0].headers()['cookie']).toBeUndefined();
 await expect.poll(()=>editor.evaluate(el=>{const f=(el as any).__storeInstance?.files[0];return {id:f?.id,loading:f?.uploadPromise.loading.value,hasPath:!!f?.uploadPromise.value};})).toEqual({id:resource.attachment_id,loading:false,hasPath:true});
 await expect(editor.getByRole('button',{name:'插入到正文 p2-browser-direct.png',exact:true})).toBeVisible();
 await editor.getByRole('button',{name:'插入到正文 p2-browser-direct.png',exact:true}).click({force:true});await page.getByRole('button',{name:'保存笔记',exact:true}).click();
 await expect.poll(async()=>((await (await request.get(base+`/api/v2/notes/${note.id}`,{headers})).json()).content)).toContain(`/api/v2/resources/${resource.attachment_id}/content`);
 const source=resource.path;await page.goto(base+'/resources?lng=zh');const transfers=page.getByRole('region',{name:'Storage transfers'});await transfers.getByLabel('Resource IDs (comma separated)',{exact:true}).fill(String(resource.attachment_id));await transfers.getByLabel('Target profile ID (local for local files)',{exact:true}).fill('local');
 await transfers.getByRole('button',{name:'Preview transfer',exact:true}).click();await expect(transfers.getByText(/1 resources,/)).toBeVisible();
 expect((await (await request.get(base+'/api/v2/resources/resolve?'+new URLSearchParams({path:source}),{headers})).json()).path).toBe(source);
 const queued=page.waitForResponse(r=>r.request().method()==='POST'&&r.url().endsWith('/api/v2/resources/transfers'));await transfers.getByRole('button',{name:'Confirm and queue transfer',exact:true}).click();const queuedResponse=await queued;expect(queuedResponse.status()).toBe(202);const job=await queuedResponse.json();
 await expect(transfers.getByRole('status')).toContainText('succeeded',{timeout:45000});
 await page.reload();const resumed=page.getByRole('region',{name:'Storage transfers'});await resumed.getByLabel('Resume monitoring transfer job ID',{exact:true}).fill(String(job.id));await expect(resumed.getByRole('status')).toContainText('succeeded');
 const resolved=await (await request.get(base+'/api/v2/resources/resolve?'+new URLSearchParams({path:source}),{headers})).json();expect(resolved.path).toMatch(/^\/api\/file\//);expect(resolved.id).toBe(resource.attachment_id);
 const bytes=await request.get(base+`/api/v2/resources/${resource.attachment_id}/content`,{headers});expect(await bytes.body()).toEqual(png);const old=await request.get(base+'/api/v2/resources/content?'+new URLSearchParams({path:source}),{headers});expect(await old.body()).toEqual(png);
 const saved=await (await request.get(base+`/api/v2/notes/${note.id}`,{headers})).json();expect(saved.content).toContain(`/api/v2/resources/${resource.attachment_id}/content`);expect(saved.content).not.toContain('X-Amz-');const associated=await (await request.get(base+`/api/v2/notes/${note.id}/attachments`,{headers})).json();expect(associated).toHaveLength(1);expect(associated[0].id).toBe(resource.attachment_id);
});
