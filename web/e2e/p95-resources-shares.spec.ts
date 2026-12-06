import {test,expect} from '@playwright/test';
const base=process.env.BLINKO_E2E_BASE_URL||'http://127.0.0.1:33095';
async function auth(request:import('@playwright/test').APIRequestContext){const r=await request.post(base+'/api/v2/auth/login',{data:{name:'p95-admin',password:'p95-local-browser-fixture'}});expect(r.ok()).toBeTruthy();return {Authorization:'Bearer '+(await r.json()).token};}
async function login(page:import('@playwright/test').Page){await page.goto(base+'/signin?lng=zh');await page.locator('input[name="用户名"]').fill('p95-admin');await page.locator('input[name="password"]').fill('p95-local-browser-fixture');await page.getByRole('button',{name:'登录',exact:true}).click();await expect(page).toHaveURL(/\/$/);}
test('original protected share admits guest image bytes and rejects cancelled access',async({page,request})=>{
 const headers=await auth(request);const png=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6nS8AAAAASUVORK5CYII=','base64');
 const upload=await request.post(base+'/api/v2/resources?name='+encodeURIComponent('分享中文.png')+'&type=image%2Fpng',{headers:{...headers,'content-type':'application/octet-stream'},data:png});expect(upload.ok()).toBeTruthy();const image=await upload.json();
 const create=await request.post(base+'/api/v2/notes',{headers,data:{content:'分享验收 '+Date.now(),note_type:0,attachment_paths:[image.path]}});expect(create.ok()).toBeTruthy();const note=await create.json();
 const shared=await request.post(base+'/api/v2/notes/'+note.id+'/share',{headers,data:{password:'123456'}});expect(shared.ok()).toBeTruthy();const key=(await shared.json()).share_encrypted_url;
 const raw=await request.get(base+image.path);expect(raw.status()).toBe(401);
 await page.goto(base+'/share/'+key+'?lng=zh');await expect(page.getByRole('button',{name:'验证',exact:true})).toBeVisible();expect(await page.locator('[data-note-id]').count()).toBe(0);
 const bytes=page.waitForResponse(r=>r.url().includes('/api/v2/public-shares/')&&r.url().includes('/content')&&r.request().method()==='POST');
 await page.goto(base+'/share/'+key+'?lng=zh&password=123456');await expect(page.getByText(note.content,{exact:true})).toBeVisible();const response=await bytes;expect(response.ok()).toBeTruthy();expect(Number(response.headers()['content-length'])).toBe(png.length);const displayed=page.locator('img[src^="blob:"]').first();await expect(displayed).toBeVisible();const displayedBytes=await displayed.evaluate(async e=>Array.from(new Uint8Array(await (await fetch((e as HTMLImageElement).src)).arrayBuffer())));expect(displayedBytes).toEqual(Array.from(png));
 expect(response.request().headers().authorization).toBeUndefined();await expect(page.locator('img[src^="blob:"]').first()).toBeVisible();
 await page.screenshot({path:'/tmp/p95-original-public-share.png',fullPage:true});
 const cancel=await request.post(base+'/api/v2/notes/'+note.id+'/share',{headers,data:{is_cancel:true}});expect(cancel.ok()).toBeTruthy();
 await page.reload();await expect(page.getByText('分享链接不可用',{exact:true})).toBeVisible();await expect(page.getByText(note.content,{exact:true})).toHaveCount(0);
});
test('original resource page creates a Chinese folder and retains it across reload',async({page,request})=>{
 const headers=await auth(request);await login(page);await page.goto(base+'/resources?lng=zh');const folder='验收目录'+Date.now();
 await page.getByRole('button',{name:'新建文件夹',exact:true}).click();await page.getByLabel('文件夹名称',{exact:true}).fill(folder);await page.getByRole('button',{name:'确认',exact:true}).click();await expect(page.getByText(folder,{exact:true})).toBeVisible();
 await page.reload();await expect(page.getByText(folder,{exact:true})).toBeVisible();await page.getByText(folder,{exact:true}).click();await expect(page).toHaveURL(new RegExp('folder='));
 const catalog=await request.get(base+'/api/v2/resources/browser',{headers});expect(catalog.ok()).toBeTruthy();expect((await catalog.json()).some((r:{is_folder:boolean;folder_name:string})=>r.is_folder&&r.folder_name===folder)).toBeTruthy();
 await page.screenshot({path:'/tmp/p95-original-resources-folder.png',fullPage:true});
});
