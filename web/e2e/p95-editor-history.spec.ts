import {test,expect} from '@playwright/test';
const base=process.env.BLINKO_E2E_BASE_URL||'http://127.0.0.1:33095';
async function fixture(request:import('@playwright/test').APIRequestContext){const r=await request.post(base+'/api/v2/auth/login',{data:{name:'p95-admin',password:'p95-local-browser-fixture'}});expect(r.ok()).toBeTruthy();return {Authorization:'Bearer '+(await r.json()).token};}
async function login(page:import('@playwright/test').Page){await page.goto(base+'/signin?lng=zh');await page.locator('input[name="用户名"]').fill('p95-admin');await page.locator('input[name="password"]').fill('p95-local-browser-fixture');await page.getByRole('button',{name:'登录',exact:true}).click();await expect(page).toHaveURL(/\/$/);}
const png=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6nS8AAAAASUVORK5CYII=','base64');
test('original image insertion saves canonical path and image deletion removes editor relation',async({page,request})=>{
 const headers=await fixture(request);const upload=await request.post(base+'/api/v2/resources?name='+encodeURIComponent('编辑图片.png')+'&type=image%2Fpng',{headers:{...headers,'content-type':'application/octet-stream'},data:png});expect(upload.ok()).toBeTruthy();const image=await upload.json();
 const marker='图片编辑验收 '+Date.now();const create=await request.post(base+'/api/v2/notes',{headers,data:{content:marker,note_type:0,attachment_paths:[image.path]}});expect(create.ok()).toBeTruthy();const note=await create.json();
 await login(page);await page.goto(base+'/detail?id='+note.id);await page.locator('[data-note-id="'+note.id+'"]').getByText(marker,{exact:true}).dblclick();
 await page.getByRole('button',{name:'插入到正文 '+image.name,exact:true}).click();await page.getByRole('button',{name:'保存笔记',exact:true}).click();
 await expect.poll(async()=>{const r=await request.get(base+'/api/v2/notes/'+note.id,{headers});return (await r.json()).content}).toContain(`/api/v2/resources/${image.id}/content`);
 const saved=await (await request.get(base+'/api/v2/notes/'+note.id,{headers})).json();expect(saved.content).not.toContain('blob:');
 // Reopen original editor and remove the resource through its confirmation flow.
 await page.reload();await page.locator('[data-note-id="'+note.id+'"]').getByText(marker,{exact:true}).dblclick();
 const deletion=page.waitForResponse(r=>r.request().method()==='DELETE'&&r.url().endsWith('/api/v2/resources/'+image.id));await page.getByRole('button',{name:'删除 '+image.name,exact:true}).click();await page.getByRole('button',{name:'确认',exact:true}).click();expect((await deletion).status()).toBe(204);
 await page.getByRole('button',{name:'保存笔记',exact:true}).click();
 await expect.poll(async()=>{const r=await request.get(base+'/api/v2/notes/'+note.id+'/detail',{headers});return (await r.json()).attachments.length}).toBe(0);
 await expect(page.getByRole('button',{name:'保存笔记',exact:true})).toHaveCount(0);
});
test('original history restores body through native save while retaining references',async({page,request})=>{
 const headers=await fixture(request);const first='历史原文 '+Date.now(),second='历史新文 '+Date.now();
 const ref=await (await request.post(base+'/api/v2/notes',{headers,data:{content:'历史引用 '+Date.now(),note_type:0}})).json();
 const note=await (await request.post(base+'/api/v2/notes',{headers,data:{content:first,note_type:0,references:[ref.id]}})).json();const patch=await request.patch(base+'/api/v2/notes/'+note.id,{headers,data:{content:second}});expect(patch.ok()).toBeTruthy();
 await login(page);await page.goto(base+'/detail?id='+note.id);const card=page.locator('[data-note-id="'+note.id+'"]');await card.hover();await card.getByRole('button',{name:'查看历史版本',exact:true}).click();
 await expect(page.getByRole('dialog').getByText(first,{exact:true})).toBeVisible();await page.getByRole('button',{name:'还原此版本',exact:true}).click();
 await expect.poll(async()=>{const r=await request.get(base+'/api/v2/notes/'+note.id,{headers});return (await r.json()).content}).toBe(first);
 const restored=await (await request.get(base+'/api/v2/notes/'+note.id+'/detail',{headers})).json();expect(restored.references.map((r:{note_id:number})=>r.note_id)).toEqual([ref.id]);expect(restored.history_count).toBe(2);
});
