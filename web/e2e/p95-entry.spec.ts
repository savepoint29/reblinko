import {test,expect} from '@playwright/test';
const base=process.env.BLINKO_E2E_BASE_URL || 'http://127.0.0.1:33095';
const name='p95-admin',password='p95-local-browser-fixture';
test.beforeAll(async({request})=>{const b=await request.get(base+'/api/v2/bootstrap');const boot=await b.json();if(boot.needs_setup)expect((await request.post(base+'/api/v2/setup/initialize',{data:{name,password}})).ok()).toBeTruthy()});
test('original Chinese login and shell use native only without disabled requests',async({page})=>{
 const requests:string[]=[];const errors:string[]=[];page.on('request',r=>{if(r.url().includes('/api/'))requests.push(r.url())});page.on('pageerror',e=>errors.push(e.message));
 await page.route('**/api/trpc/**',r=>r.abort());
 await page.goto(base+'/signin?lng=zh');
 await page.locator('input[name="用户名"]').fill(name);await page.locator('input[name="password"]').fill(password);await page.getByRole('button',{name:'登录',exact:true}).click();
 await expect(page).toHaveURL(/\/$/);
 await expect(page.locator('#page-wrap')).toBeVisible();
 expect(requests.filter(r=>/\/(ai|rag|conversation|message|aiTask|plugin|follows|notifications)(\/|\?)/.test(r))).toEqual([]);
 expect(requests.filter(r=>/\/api\/(trpc|auth)\//.test(r))).toEqual([]);
 expect(errors).toEqual([]);
 await expect(page.locator('[data-note-id]').first()).toBeVisible();await page.screenshot({path:'/tmp/p95-original-shell-desktop.png',fullPage:true});
});
test('hidden deep links do not mount modules or dispatch domain queries',async({page})=>{
 for(const path of ['/ai','/quickai','/quicktool','/plugin','/hub','/oauth-callback','/ai-share/1']){
  const calls:string[]=[];const listener=(r:any)=>calls.push(r.url());page.on('request',listener);await page.goto(base+path);await expect(page.getByRole('status')).toContainText('暂未开放');await page.reload();await expect(page.getByRole('status')).toContainText('暂未开放');page.off('request',listener);expect(calls.filter(r=>r.includes('/api/'))).toEqual([]);
 }
});
