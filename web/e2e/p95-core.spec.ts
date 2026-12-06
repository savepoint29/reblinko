import {test,expect} from '@playwright/test';
const base=process.env.BLINKO_E2E_BASE_URL||'http://127.0.0.1:33095';
const name='p95-admin',password='p95-local-browser-fixture';
async function login(page:import('@playwright/test').Page){await page.goto(base+'/signin?lng=zh');await page.locator('input[name="用户名"]').fill(name);await page.locator('input[name="password"]').fill(password);await page.getByRole('button',{name:'登录',exact:true}).click();await expect(page).toHaveURL(/\/$/);}
test('original editor blocks incomplete reference load and keeps snapshot after failed save',async({page,request})=>{
 const auth=await request.post(base+'/api/v2/auth/login',{data:{name,password}});const {token}=await auth.json();const headers={Authorization:'Bearer '+token};
 const ref=await (await request.post(base+'/api/v2/notes',{headers,data:{content:'引用中文 '+Date.now(),note_type:0}})).json();
 const resource=await (await request.post(base+'/api/v2/resources?name=p95-editor.txt&type=text%2Fplain',{headers:{...headers,'content-type':'application/octet-stream'},data:'原始附件字节'})).json();
 const note=await (await request.post(base+'/api/v2/notes',{headers,data:{content:'编辑验收正文 '+Date.now(),note_type:0,references:[ref.id],attachment_paths:[resource.path]}})).json();
 await login(page);await page.goto(base+'/detail?id='+note.id);
 const card=page.locator('[data-note-id="'+note.id+'"]');await expect(card).toBeVisible();
 let allow:()=>void=()=>{};const blocked=new Promise<void>(resolve=>{allow=resolve});
 await page.route('**/api/v2/notes/'+note.id+'/detail',async route=>{await blocked;await route.continue()});
 await card.getByText(note.content,{exact:true}).dblclick();await expect(page.getByRole('status').filter({hasText:'正在加载笔记'})).toBeVisible();
 await expect(page.getByRole('button',{name:'保存笔记'})).toHaveCount(0);allow();
 const editor=page.locator('#vditor-edit .vditor-ir [contenteditable="true"]');await expect(editor).toBeVisible();
 let reject=true;const writes:string[]=[];
 await page.route('**/api/v2/notes/'+note.id,async route=>{if(route.request().method()==='PATCH'){writes.push(route.request().postData()||'');if(reject)return route.fulfill({status:503,contentType:'application/json',body:'{"error":"injected save failure"}'});}await route.continue()});
 await editor.click();await page.keyboard.press('Control+End');await page.keyboard.type(' 保存后保留引用');
 await page.getByRole('button',{name:'保存笔记'}).click();await expect.poll(()=>writes.length).toBe(1);
 await expect(editor).toContainText('保存后保留引用');expect(JSON.parse(writes[0]).references).toEqual([ref.id]);expect(JSON.parse(writes[0]).attachment_paths).toEqual([resource.path]);
 reject=false;await page.getByRole('button',{name:'保存笔记'}).click();await expect.poll(()=>writes.length).toBe(2);
 await expect.poll(async()=>{const r=await request.get(base+'/api/v2/notes/'+note.id+'/detail',{headers});return (await r.json()).note.content}).toContain('保存后保留引用');
 const saved=await (await request.get(base+'/api/v2/notes/'+note.id+'/detail',{headers})).json();expect(saved.references.map((r:{note_id:number})=>r.note_id)).toEqual([ref.id]);expect(saved.attachments.map((a:{id:number})=>a.id)).toContain(resource.id);
});
test('original settings expose native data operations and MCP without AI queries',async({page})=>{
 const calls:string[]=[];page.on('request',r=>{if(r.url().includes('/api/'))calls.push(r.url())});await login(page);await page.goto(base+'/settings');
 await expect(page.getByText('基本信息',{exact:true}).first()).toBeVisible();await page.getByRole('button',{name:'导入',exact:true}).click();
 await expect(page.getByLabel('Data operations')).toBeVisible();await expect(page.getByText('完整实例备份',{exact:true})).toBeVisible();
 await page.getByRole('button',{name:'MCP',exact:true}).click();await expect(page.getByText('MCP').first()).toBeVisible();
 expect(calls.filter(url=>/\/api\/(trpc|auth)\//.test(url))).toEqual([]);expect(calls.filter(url=>/\/(ai|conversation|aiTask|plugin|notifications)(\/|\?)/.test(url))).toEqual([]);
 await page.screenshot({path:'/tmp/p95-original-settings-desktop.png',fullPage:true});
});
test('original notes shell works on mobile viewport',async({page,request})=>{const auth=await request.post(base+'/api/v2/auth/login',{data:{name,password}});const headers={Authorization:'Bearer '+(await auth.json()).token};const marker='移动端中文长内容验收 '+Date.now();expect((await request.post(base+'/api/v2/notes',{headers,data:{content:marker+'\n\n'+('中文长正文与换行。'.repeat(20)),note_type:0}})).ok()).toBeTruthy();await page.route('**://api.iconify.design/**',r=>r.abort());await page.setViewportSize({width:390,height:844});await login(page);await expect(page.locator('#page-wrap')).toBeVisible();await expect(page.getByText(marker,{exact:true})).toBeVisible();await expect(page.locator('div[style*="bottom: 110px"] svg')).toBeVisible();await page.screenshot({path:'/tmp/p95-original-shell-mobile.png',fullPage:true});});
